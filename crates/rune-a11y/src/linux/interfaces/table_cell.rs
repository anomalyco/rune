//! `org.a11y.atspi.TableCell` interface exposing cell position, 4-int span, enclosing table,
//! and scoped column/row header cells.

use rune_dbus::{
    CallContext, Decoder, EncodedBody, Interface, MethodError, Value, dbus_properties, fdo,
};

use crate::model::NodeId;

use super::super::node::PlatformNode;
use super::super::wire::{Error, ObjectAddress, ObjectId};
use super::{map_node_error, optional_object_address};

pub(crate) struct TableCellInterface {
    bus_name: String,
    node: PlatformNode,
}

impl TableCellInterface {
    pub(crate) fn new(bus_name: String, node: PlatformNode) -> Self {
        Self { bus_name, node }
    }

    fn map_err(&self) -> impl '_ + FnOnce(Error) -> MethodError {
        |error| map_node_error(&self.node, error)
    }

    fn map_nodes(&self, nodes: Vec<NodeId>) -> Vec<ObjectAddress> {
        let adapter = self.node.adapter_id();
        nodes
            .into_iter()
            .map(|node| ObjectId::Node { adapter, node }.to_address(&self.bus_name))
            .collect()
    }

    fn table_address(&self) -> fdo::Result<ObjectAddress> {
        let table = self
            .node
            .table_cell_table()
            .map_err(self.map_err())?
            .map(|node| ObjectId::Node {
                adapter: self.node.adapter_id(),
                node,
            });
        Ok(optional_object_address(&self.bus_name, table).0)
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

impl Interface for TableCellInterface {
    fn name(&self) -> &'static str {
        "org.a11y.atspi.TableCell"
    }

    dbus_properties!(
        self,
        get: {
            "ColumnSpan": "i" => self.node.table_cell_span().map(|(_, c)| c).map_err(self.map_err()),
            "RowSpan": "i" => self.node.table_cell_span().map(|(r, _)| r).map_err(self.map_err()),
            "Position": "(ii)" => self
                .node
                .table_cell_position()
                .map(|(r, c)| Value::Struct(vec![Value::I32(r), Value::I32(c)]))
                .map_err(self.map_err()),
            "Table": "(so)" => self.table_address(),
        }
    );

    fn expected_method_signature(&self, member: &str) -> Option<&'static str> {
        match member {
            "GetRowColumnSpan" | "GetColumnHeaderCells" | "GetRowHeaderCells" => Some(""),
            _ => None,
        }
    }

    fn introspect_methods(&self, out: &mut String) {
        out.push_str(r#"    <method name="GetRowColumnSpan"><arg type="i" direction="out"/><arg type="i" direction="out"/><arg type="i" direction="out"/><arg type="i" direction="out"/></method>
    <method name="GetColumnHeaderCells"><arg type="a(so)" direction="out"/></method>
    <method name="GetRowHeaderCells"><arg type="a(so)" direction="out"/></method>
"#);
    }

    fn call(
        &self,
        _ctx: &CallContext<'_>,
        member: &str,
        _args: &mut Decoder<'_>,
    ) -> fdo::Result<EncodedBody> {
        match member {
            "GetRowColumnSpan" => Ok(EncodedBody::encode(&self.get_row_column_span()?)?),
            "GetColumnHeaderCells" => Ok(EncodedBody::encode(&(self.get_column_header_cells()?,))?),
            "GetRowHeaderCells" => Ok(EncodedBody::encode(&(self.get_row_header_cells()?,))?),
            other => Err(MethodError::unknown_method(other)),
        }
    }
}