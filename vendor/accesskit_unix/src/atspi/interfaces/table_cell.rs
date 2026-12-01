// Copyright 2022 The AccessKit Authors. All rights reserved.
// Licensed under the Apache License, Version 2.0 (found in
// the LICENSE-APACHE file) or the MIT license (found in
// the LICENSE-MIT file), at your option.

// Rune (vendor/accesskit_unix.patch): a table cell's place, span and table (AT-SPI TableCell), which
// Orca reads with a merged cell. Header cells aren't linked: none are listed.

use accesskit_atspi_common::PlatformNode;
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

    fn get_column_header_cells(&self) -> Vec<OwnedObjectAddress> {
        Vec::new()
    }

    fn get_row_header_cells(&self) -> Vec<OwnedObjectAddress> {
        Vec::new()
    }
}
