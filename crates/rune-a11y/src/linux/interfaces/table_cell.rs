//! `org.a11y.atspi.TableCell` interface exposing cell position, 4-int span, enclosing table,
//! and scoped column/row header cells.

use zbus::names::OwnedUniqueName;
use zbus::{fdo, interface};

use crate::model::NodeId;

use super::super::node::PlatformNode;
use super::super::wire::{Error, ObjectAddress, ObjectId};
use super::{map_node_error, optional_object_address};

pub(crate) struct TableCellInterface {
    bus_name: OwnedUniqueName,
    node: PlatformNode,
}

impl TableCellInterface {
    pub(crate) fn new(bus_name: OwnedUniqueName, node: PlatformNode) -> Self {
        Self { bus_name, node }
    }

    fn map_err(&self) -> impl '_ + FnOnce(Error) -> fdo::Error {
        |error| map_node_error(&self.node, error)
    }

    fn map_nodes(&self, nodes: Vec<NodeId>) -> Vec<ObjectAddress> {
        let adapter = self.node.adapter_id();
        let bus_name = self.bus_name.inner();
        nodes
            .into_iter()
            .map(|node| ObjectId::Node { adapter, node }.to_address(bus_name))
            .collect()
    }
}

#[interface(name = "org.a11y.atspi.TableCell")]
impl TableCellInterface {
    #[zbus(property)]
    fn column_span(&self) -> fdo::Result<i32> {
        Ok(self.node.table_cell_span().map_err(self.map_err())?.1)
    }

    #[zbus(property)]
    fn row_span(&self) -> fdo::Result<i32> {
        Ok(self.node.table_cell_span().map_err(self.map_err())?.0)
    }

    #[zbus(property)]
    fn position(&self) -> fdo::Result<(i32, i32)> {
        self.node.table_cell_position().map_err(self.map_err())
    }

    #[zbus(property)]
    fn table(&self) -> fdo::Result<ObjectAddress> {
        let table = self
            .node
            .table_cell_table()
            .map_err(self.map_err())?
            .map(|node| ObjectId::Node {
                adapter: self.node.adapter_id(),
                node,
            });
        Ok(optional_object_address(self.bus_name.inner(), table).0)
    }

    /// Row, column, row span, and column span as `at-spi2-core`'s `TableCell.xml` defines it
    /// (four integers without a leading boolean, matching `libatspi` and Orca).
    fn get_row_column_span(&self) -> fdo::Result<(i32, i32, i32, i32)> {
        let (row, column) = self.node.table_cell_position().map_err(self.map_err())?;
        let (rows, columns) = self.node.table_cell_span().map_err(self.map_err())?;
        Ok((row, column, rows, columns))
    }

    fn get_column_header_cells(&self) -> fdo::Result<Vec<ObjectAddress>> {
        self.node
            .table_cell_column_header_cells()
            .map(|nodes| self.map_nodes(nodes))
            .map_err(self.map_err())
    }

    fn get_row_header_cells(&self) -> fdo::Result<Vec<ObjectAddress>> {
        self.node
            .table_cell_row_header_cells()
            .map(|nodes| self.map_nodes(nodes))
            .map_err(self.map_err())
    }
}