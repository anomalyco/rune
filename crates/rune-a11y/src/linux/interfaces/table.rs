//! `org.a11y.atspi.Table` interface exposing table dimensions, caption/summary, cell coordinate
//! and direct-child-index lookups, spans, row/column headers, descriptions, and selection queries/actions
//! (matching `at-spi2-core`'s `Table.xml`).

use rune_dbus::{CallContext, Decoder, EncodedBody, Interface, MethodError, dbus_properties, fdo};

use crate::model::NodeId;

use super::super::node::PlatformNode;
use super::super::wire::{Error, ObjectAddress, ObjectId, Result};
use super::{map_node_error, optional_object_address};

pub(crate) struct TableInterface {
    bus_name: String,
    node: PlatformNode,
}

impl TableInterface {
    pub(crate) fn new(bus_name: String, node: PlatformNode) -> Self {
        Self { bus_name, node }
    }

    fn map_err(&self) -> impl '_ + FnOnce(Error) -> MethodError {
        |error| map_node_error(&self.node, error)
    }

    fn optional_address(&self, target: Result<Option<NodeId>>) -> fdo::Result<(ObjectAddress,)> {
        let obj = target.map_err(self.map_err())?.map(|node| ObjectId::Node {
            adapter: self.node.adapter_id(),
            node,
        });
        Ok(optional_object_address(&self.bus_name, obj))
    }

    pub(crate) fn dispatch(
        &self,
        member: &str,
        args: &mut Decoder<'_>,
    ) -> fdo::Result<EncodedBody> {
        match member {
            "GetAccessibleAt" => {
                let row = args.read_i32()?;
                let col = args.read_i32()?;
                Ok(EncodedBody::encode(&self.optional_address(
                    self.node.table_accessible_at(row, col),
                )?)?)
            }
            "GetIndexAt" => {
                let row = args.read_i32()?;
                let col = args.read_i32()?;
                let idx = self.node.table_index_at(row, col).map_err(self.map_err())?;
                Ok(EncodedBody::encode(&(idx,))?)
            }
            "GetRowAtIndex" => {
                let index = args.read_i32()?;
                let row = self
                    .node
                    .table_row_at_index(index)
                    .map_err(self.map_err())?;
                Ok(EncodedBody::encode(&(row,))?)
            }
            "GetColumnAtIndex" => {
                let index = args.read_i32()?;
                let col = self
                    .node
                    .table_column_at_index(index)
                    .map_err(self.map_err())?;
                Ok(EncodedBody::encode(&(col,))?)
            }
            "GetRowDescription" => {
                let row = args.read_i32()?;
                let desc = self
                    .node
                    .table_row_description(row)
                    .map_err(self.map_err())?;
                Ok(EncodedBody::encode(&(desc,))?)
            }
            "GetColumnDescription" => {
                let col = args.read_i32()?;
                let desc = self
                    .node
                    .table_column_description(col)
                    .map_err(self.map_err())?;
                Ok(EncodedBody::encode(&(desc,))?)
            }
            "GetRowExtentAt" => {
                let row = args.read_i32()?;
                let col = args.read_i32()?;
                let ext = self
                    .node
                    .table_row_extent_at(row, col)
                    .map_err(self.map_err())?;
                Ok(EncodedBody::encode(&(ext,))?)
            }
            "GetColumnExtentAt" => {
                let row = args.read_i32()?;
                let col = args.read_i32()?;
                let ext = self
                    .node
                    .table_column_extent_at(row, col)
                    .map_err(self.map_err())?;
                Ok(EncodedBody::encode(&(ext,))?)
            }
            "GetRowHeader" => {
                let row = args.read_i32()?;
                Ok(EncodedBody::encode(
                    &self.optional_address(self.node.table_row_header(row))?,
                )?)
            }
            "GetColumnHeader" => {
                let col = args.read_i32()?;
                Ok(EncodedBody::encode(
                    &self.optional_address(self.node.table_column_header(col))?,
                )?)
            }
            "GetSelectedRows" => {
                let rows = self.node.table_selected_rows().map_err(self.map_err())?;
                Ok(EncodedBody::encode(&(rows,))?)
            }
            "GetSelectedColumns" => {
                let cols = self.node.table_selected_columns().map_err(self.map_err())?;
                Ok(EncodedBody::encode(&(cols,))?)
            }
            "IsRowSelected" => {
                let row = args.read_i32()?;
                let sel = self
                    .node
                    .table_is_row_selected(row)
                    .map_err(self.map_err())?;
                Ok(EncodedBody::encode(&(sel,))?)
            }
            "IsColumnSelected" => {
                let col = args.read_i32()?;
                let sel = self
                    .node
                    .table_is_column_selected(col)
                    .map_err(self.map_err())?;
                Ok(EncodedBody::encode(&(sel,))?)
            }
            "IsSelected" => {
                let row = args.read_i32()?;
                let col = args.read_i32()?;
                let sel = self
                    .node
                    .table_is_selected(row, col)
                    .map_err(self.map_err())?;
                Ok(EncodedBody::encode(&(sel,))?)
            }
            "AddRowSelection" => {
                let row = args.read_i32()?;
                let ok = self
                    .node
                    .table_add_row_selection(row)
                    .map_err(self.map_err())?;
                Ok(EncodedBody::encode(&(ok,))?)
            }
            "AddColumnSelection" => {
                let col = args.read_i32()?;
                let ok = self
                    .node
                    .table_add_column_selection(col)
                    .map_err(self.map_err())?;
                Ok(EncodedBody::encode(&(ok,))?)
            }
            "RemoveRowSelection" => {
                let row = args.read_i32()?;
                let ok = self
                    .node
                    .table_remove_row_selection(row)
                    .map_err(self.map_err())?;
                Ok(EncodedBody::encode(&(ok,))?)
            }
            "RemoveColumnSelection" => {
                let col = args.read_i32()?;
                let ok = self
                    .node
                    .table_remove_column_selection(col)
                    .map_err(self.map_err())?;
                Ok(EncodedBody::encode(&(ok,))?)
            }
            "GetRowColumnExtentsAtIndex" => {
                let index = args.read_i32()?;
                let extents = self
                    .node
                    .table_row_column_extents_at_index(index)
                    .map_err(self.map_err())?;
                Ok(EncodedBody::encode(&extents)?)
            }
            other => Err(MethodError::unknown_method(other)),
        }
    }
}

impl Interface for TableInterface {
    fn name(&self) -> &'static str {
        "org.a11y.atspi.Table"
    }

    dbus_properties!(
        self,
        get: {
            "NRows": "i" => self.node.table_n_rows().map_err(self.map_err()),
            "NColumns": "i" => self.node.table_n_columns().map_err(self.map_err()),
            "Caption": "(so)" => self.optional_address(self.node.table_caption()).map(|t| t.0),
            "Summary": "(so)" => self.optional_address(self.node.table_summary()).map(|t| t.0),
            "NSelectedRows": "i" => self.node.table_n_selected_rows().map_err(self.map_err()),
            "NSelectedColumns": "i" => self.node.table_n_selected_columns().map_err(self.map_err()),
        }
    );

    fn expected_method_signature(&self, member: &str) -> Option<&'static str> {
        match member {
            "GetSelectedRows" | "GetSelectedColumns" => Some(""),
            "GetRowAtIndex"
            | "GetColumnAtIndex"
            | "GetRowDescription"
            | "GetColumnDescription"
            | "GetRowHeader"
            | "GetColumnHeader"
            | "IsRowSelected"
            | "IsColumnSelected"
            | "AddRowSelection"
            | "AddColumnSelection"
            | "RemoveRowSelection"
            | "RemoveColumnSelection"
            | "GetRowColumnExtentsAtIndex" => Some("i"),
            "GetAccessibleAt" | "GetIndexAt" | "GetRowExtentAt" | "GetColumnExtentAt"
            | "IsSelected" => Some("ii"),
            _ => None,
        }
    }

    fn introspect_methods(&self, out: &mut String) {
        out.push_str(
            r#"    <method name="GetAccessibleAt"><arg name="row" type="i" direction="in"/><arg name="column" type="i" direction="in"/><arg type="(so)" direction="out"/></method>
    <method name="GetIndexAt"><arg name="row" type="i" direction="in"/><arg name="column" type="i" direction="in"/><arg type="i" direction="out"/></method>
    <method name="GetRowAtIndex"><arg name="index" type="i" direction="in"/><arg type="i" direction="out"/></method>
    <method name="GetColumnAtIndex"><arg name="index" type="i" direction="in"/><arg type="i" direction="out"/></method>
    <method name="GetRowDescription"><arg name="row" type="i" direction="in"/><arg type="s" direction="out"/></method>
    <method name="GetColumnDescription"><arg name="column" type="i" direction="in"/><arg type="s" direction="out"/></method>
    <method name="GetRowExtentAt"><arg name="row" type="i" direction="in"/><arg name="column" type="i" direction="in"/><arg type="i" direction="out"/></method>
    <method name="GetColumnExtentAt"><arg name="row" type="i" direction="in"/><arg name="column" type="i" direction="in"/><arg type="i" direction="out"/></method>
    <method name="GetRowHeader"><arg name="row" type="i" direction="in"/><arg type="(so)" direction="out"/></method>
    <method name="GetColumnHeader"><arg name="column" type="i" direction="in"/><arg type="(so)" direction="out"/></method>
    <method name="GetSelectedRows"><arg type="ai" direction="out"/></method>
    <method name="GetSelectedColumns"><arg type="ai" direction="out"/></method>
    <method name="IsRowSelected"><arg name="row" type="i" direction="in"/><arg type="b" direction="out"/></method>
    <method name="IsColumnSelected"><arg name="column" type="i" direction="in"/><arg type="b" direction="out"/></method>
    <method name="IsSelected"><arg name="row" type="i" direction="in"/><arg name="column" type="i" direction="in"/><arg type="b" direction="out"/></method>
    <method name="AddRowSelection"><arg name="row" type="i" direction="in"/><arg type="b" direction="out"/></method>
    <method name="AddColumnSelection"><arg name="column" type="i" direction="in"/><arg type="b" direction="out"/></method>
    <method name="RemoveRowSelection"><arg name="row" type="i" direction="in"/><arg type="b" direction="out"/></method>
    <method name="RemoveColumnSelection"><arg name="column" type="i" direction="in"/><arg type="b" direction="out"/></method>
    <method name="GetRowColumnExtentsAtIndex"><arg name="index" type="i" direction="in"/><arg type="b" direction="out"/><arg name="row" type="i" direction="out"/><arg name="col" type="i" direction="out"/><arg name="row_extents" type="i" direction="out"/><arg name="col_extents" type="i" direction="out"/><arg name="is_selected" type="b" direction="out"/></method>
"#,
        );
    }

    fn call(
        &self,
        _ctx: &CallContext<'_>,
        member: &str,
        args: &mut Decoder<'_>,
    ) -> fdo::Result<EncodedBody> {
        self.dispatch(member, args)
    }
}
