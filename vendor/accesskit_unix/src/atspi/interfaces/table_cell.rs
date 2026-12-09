// Copyright 2022 The AccessKit Authors. All rights reserved.
// Licensed under the Apache License, Version 2.0 (found in
// the LICENSE-APACHE file) or the MIT license (found in
// the LICENSE-MIT file), at your option.

// Rune (vendor/accesskit_unix.patch): a table cell's place, span, table and column/row header
// cells (AT-SPI TableCell), which Orca reads with merged cells and headers.

use accesskit_atspi_common::{FullNodeId, PlatformNode};
use zbus::{fdo, interface, names::OwnedUniqueName};

use crate::atspi::{ObjectId, OwnedObjectAddress};

pub(crate) struct TableCellInterface {
    bus_name: OwnedUniqueName,
    node: PlatformNode,
}

impl TableCellInterface {
    pub fn new(bus_name: OwnedUniqueName, node: PlatformNode) -> Self {
        Self { bus_name, node }
    }

    fn map_error(&self) -> impl '_ + FnOnce(accesskit_atspi_common::Error) -> fdo::Error {
        |error| crate::util::map_error_from_node(&self.node, error)
    }

    fn map_nodes(&self, nodes: Vec<FullNodeId>) -> Vec<OwnedObjectAddress> {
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
        Ok(self.node.table_cell_span().map_err(self.map_error())?.1)
    }

    #[zbus(property)]
    fn row_span(&self) -> fdo::Result<i32> {
        Ok(self.node.table_cell_span().map_err(self.map_error())?.0)
    }

    #[zbus(property)]
    fn position(&self) -> fdo::Result<(i32, i32)> {
        self.node.table_cell_position().map_err(self.map_error())
    }

    #[zbus(property)]
    fn table(&self) -> fdo::Result<OwnedObjectAddress> {
        let table = self.node.table_cell_table().map_err(self.map_error())?.map(|node| ObjectId::Node { adapter: self.node.adapter_id(), node });
        Ok(super::optional_object_address(&self.bus_name, table).0)
    }

    /// Row, column, rows and columns, as at-spi2-core's TableCell.xml has it (four integers,
    /// which libatspi and so Orca read; atspi-proxies' leading bool isn't sent).
    fn get_row_column_span(&self) -> fdo::Result<(i32, i32, i32, i32)> {
        let (row, column) = self.node.table_cell_position().map_err(self.map_error())?;
        let (rows, columns) = self.node.table_cell_span().map_err(self.map_error())?;
        Ok((row, column, rows, columns))
    }

    fn get_column_header_cells(&self) -> fdo::Result<Vec<OwnedObjectAddress>> {
        self.node
            .table_cell_column_header_cells()
            .map(|nodes| self.map_nodes(nodes))
            .map_err(self.map_error())
    }

    fn get_row_header_cells(&self) -> fdo::Result<Vec<OwnedObjectAddress>> {
        self.node
            .table_cell_row_header_cells()
            .map(|nodes| self.map_nodes(nodes))
            .map_err(self.map_error())
    }
}
