//! `org.a11y.atspi.Value` and `org.a11y.atspi.Selection` interfaces.

use rune_dbus::{
    CallContext, Decoder, EncodedBody, Interface, MethodError, Value, dbus_properties, fdo,
};

use super::super::node::PlatformNode;
use super::super::wire::{Error, ObjectId};
use super::{map_node_error, optional_object_address};

pub(crate) struct ValueInterface {
    node: PlatformNode,
}

impl ValueInterface {
    pub(crate) fn new(node: PlatformNode) -> Self {
        Self { node }
    }

    fn map_err(&self) -> impl '_ + FnOnce(Error) -> MethodError {
        |error| map_node_error(&self.node, error)
    }
}

impl Interface for ValueInterface {
    fn name(&self) -> &'static str {
        "org.a11y.atspi.Value"
    }

    dbus_properties!(
        self,
        get: {
            "MinimumValue": "d" => self.node.minimum_value().map_err(self.map_err()),
            "MaximumValue": "d" => self.node.maximum_value().map_err(self.map_err()),
            "MinimumIncrement": "d" => self.node.minimum_increment().map_err(self.map_err()),
            "CurrentValue": "d" => self.node.current_value().map_err(self.map_err()),
            "Text": "s" => self.node.value_text().map_err(self.map_err()),
        },
        set: {
            "CurrentValue": Value::F64(value) => self.node.set_current_value(value).map_err(self.map_err()),
        }
    );

    fn call(
        &self,
        _ctx: &CallContext<'_>,
        member: &str,
        _args: &mut Decoder<'_>,
    ) -> fdo::Result<EncodedBody> {
        Err(MethodError::unknown_method(member))
    }
}

pub(crate) struct SelectionInterface {
    bus_name: String,
    node: PlatformNode,
}

impl SelectionInterface {
    pub(crate) fn new(bus_name: String, node: PlatformNode) -> Self {
        Self { bus_name, node }
    }

    fn map_err(&self) -> impl '_ + FnOnce(Error) -> MethodError {
        |error| map_node_error(&self.node, error)
    }
}

fn map_child_index(index: i32) -> fdo::Result<usize> {
    usize::try_from(index)
        .map_err(|_| MethodError::invalid_args("Index can't be negative."))
}

impl Interface for SelectionInterface {
    fn name(&self) -> &'static str {
        "org.a11y.atspi.Selection"
    }

    dbus_properties!(
        self,
        get: {
            "NSelectedChildren": "i" => self.node.n_selected_children().map_err(self.map_err()),
        }
    );

    fn expected_method_signature(&self, member: &str) -> Option<&'static str> {
        match member {
            "GetSelectedChild"
            | "SelectChild"
            | "DeselectSelectedChild"
            | "IsChildSelected"
            | "DeselectChild" => Some("i"),
            "SelectAll" | "ClearSelection" => Some(""),
            _ => None,
        }
    }

    fn introspect_methods(&self, out: &mut String) {
        out.push_str(r#"    <method name="GetSelectedChild"><arg type="i" direction="in"/><arg type="(so)" direction="out"/></method>
    <method name="SelectChild"><arg type="i" direction="in"/><arg type="b" direction="out"/></method>
    <method name="DeselectSelectedChild"><arg type="i" direction="in"/><arg type="b" direction="out"/></method>
    <method name="IsChildSelected"><arg type="i" direction="in"/><arg type="b" direction="out"/></method>
    <method name="SelectAll"><arg type="b" direction="out"/></method>
    <method name="ClearSelection"><arg type="b" direction="out"/></method>
    <method name="DeselectChild"><arg type="i" direction="in"/><arg type="b" direction="out"/></method>
"#);
    }

    fn call(
        &self,
        _ctx: &CallContext<'_>,
        member: &str,
        args: &mut Decoder<'_>,
    ) -> fdo::Result<EncodedBody> {
        match member {
            "GetSelectedChild" => {
                let idx = map_child_index(args.read_i32()?)?;
                let child = self
                    .node
                    .selected_child(idx)
                    .map_err(self.map_err())?
                    .map(|child| ObjectId::Node { adapter: self.node.adapter_id(), node: child });
                Ok(EncodedBody::encode(&optional_object_address(&self.bus_name, child))?)
            }
            "SelectChild" => {
                let idx = map_child_index(args.read_i32()?)?;
                let ok = self.node.select_child(idx).map_err(self.map_err())?;
                Ok(EncodedBody::encode(&(ok,))?)
            }
            "DeselectSelectedChild" => {
                let idx = map_child_index(args.read_i32()?)?;
                let ok = self.node.deselect_selected_child(idx).map_err(self.map_err())?;
                Ok(EncodedBody::encode(&(ok,))?)
            }
            "IsChildSelected" => {
                let idx = map_child_index(args.read_i32()?)?;
                let ok = self.node.is_child_selected(idx).map_err(self.map_err())?;
                Ok(EncodedBody::encode(&(ok,))?)
            }
            "SelectAll" => {
                let ok = self.node.select_all().map_err(self.map_err())?;
                Ok(EncodedBody::encode(&(ok,))?)
            }
            "ClearSelection" => {
                let ok = self.node.clear_selection().map_err(self.map_err())?;
                Ok(EncodedBody::encode(&(ok,))?)
            }
            "DeselectChild" => {
                let idx = map_child_index(args.read_i32()?)?;
                let ok = self.node.deselect_child(idx).map_err(self.map_err())?;
                Ok(EncodedBody::encode(&(ok,))?)
            }
            other => Err(MethodError::unknown_method(other)),
        }
    }
}