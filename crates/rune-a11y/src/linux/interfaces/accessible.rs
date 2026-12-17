//! `org.a11y.atspi.Accessible` (node and root) and `org.a11y.atspi.Application` interfaces.

use std::sync::{Arc, OnceLock};

use rune_dbus::{
    CallContext, Decoder, EncodedBody, Interface, MethodError, Value, dbus_properties, fdo,
};

use super::super::node::{PlatformNode, PlatformRoot};
use super::super::wire::{Error, NodeIdOrRoot, ObjectAddress, ObjectId, RelationType};
use super::{map_node_error, map_root_error, optional_object_address};

pub(crate) struct NodeAccessibleInterface {
    bus_name: String,
    node: PlatformNode,
}

impl NodeAccessibleInterface {
    pub(crate) fn new(bus_name: String, node: PlatformNode) -> Self {
        Self { bus_name, node }
    }

    fn map_err(&self) -> impl '_ + FnOnce(Error) -> MethodError {
        |error| map_node_error(&self.node, error)
    }

    fn parent(&self) -> fdo::Result<ObjectAddress> {
        self.node.parent().map_err(self.map_err()).map(|parent| {
            match parent {
                NodeIdOrRoot::Node(node) => ObjectId::Node {
                    adapter: self.node.adapter_id(),
                    node,
                },
                NodeIdOrRoot::Root => ObjectId::Root,
            }
            .to_address(&self.bus_name)
        })
    }
}

impl Interface for NodeAccessibleInterface {
    fn name(&self) -> &'static str {
        "org.a11y.atspi.Accessible"
    }

    dbus_properties!(
        self,
        get: {
            "Name": "s" => self.node.name().map_err(self.map_err()),
            "Description": "s" => self.node.description().map_err(self.map_err()),
            "Parent": "(so)" => self.parent(),
            "ChildCount": "i" => self.node.child_count().map_err(self.map_err()),
            "Locale": "s" => self.node.locale().map_err(self.map_err()),
            "AccessibleId": "s" => self.node.accessible_id().map_err(self.map_err()),
        }
    );

    fn expected_method_signature(&self, member: &str) -> Option<&'static str> {
        match member {
            "GetChildAtIndex" => Some("i"),
            "GetChildren"
            | "GetIndexInParent"
            | "GetRelationSet"
            | "GetRole"
            | "GetLocalizedRoleName"
            | "GetState"
            | "GetAttributes"
            | "GetApplication"
            | "GetInterfaces" => Some(""),
            _ => None,
        }
    }

    fn introspect_methods(&self, out: &mut String) {
        out.push_str(r#"    <method name="GetChildAtIndex"><arg type="i" direction="in"/><arg type="(so)" direction="out"/></method>
    <method name="GetChildren"><arg type="a(so)" direction="out"/></method>
    <method name="GetIndexInParent"><arg type="i" direction="out"/></method>
    <method name="GetRelationSet"><arg type="a(ua(so))" direction="out"/></method>
    <method name="GetRole"><arg type="u" direction="out"/></method>
    <method name="GetLocalizedRoleName"><arg type="s" direction="out"/></method>
    <method name="GetState"><arg type="au" direction="out"/></method>
    <method name="GetAttributes"><arg type="a{ss}" direction="out"/></method>
    <method name="GetApplication"><arg type="(so)" direction="out"/></method>
    <method name="GetInterfaces"><arg type="as" direction="out"/></method>
"#);
    }

    fn call(
        &self,
        _ctx: &CallContext<'_>,
        member: &str,
        args: &mut Decoder<'_>,
    ) -> fdo::Result<EncodedBody> {
        match member {
            "GetChildAtIndex" => {
                let index = args.read_i32()?;
                let index = usize::try_from(index)
                    .map_err(|_| MethodError::invalid_args("Index can't be negative."))?;
                let child = self
                    .node
                    .child_at_index(index)
                    .map_err(self.map_err())?
                    .map(|child| ObjectId::Node {
                        adapter: self.node.adapter_id(),
                        node: child,
                    });
                Ok(EncodedBody::encode(&optional_object_address(&self.bus_name, child))?)
            }
            "GetChildren" => {
                let children: Vec<ObjectAddress> = self
                    .node
                    .map_children(|child| {
                        ObjectId::Node {
                            adapter: self.node.adapter_id(),
                            node: child,
                        }
                        .to_address(&self.bus_name)
                    })
                    .map_err(self.map_err())?;
                Ok(EncodedBody::encode(&(children,))?)
            }
            "GetIndexInParent" => {
                let idx = self.node.index_in_parent().map_err(self.map_err())?;
                Ok(EncodedBody::encode(&(idx,))?)
            }
            "GetRelationSet" => {
                let set: Vec<(RelationType, Vec<ObjectAddress>)> = self
                    .node
                    .relation_set(|relation| {
                        ObjectId::Node {
                            adapter: self.node.adapter_id(),
                            node: relation,
                        }
                        .to_address(&self.bus_name)
                    })
                    .map(|set| set.into_iter().collect())
                    .map_err(self.map_err())?;
                Ok(EncodedBody::encode(&(set,))?)
            }
            "GetRole" => {
                let role = self.node.role().map_err(self.map_err())?;
                Ok(EncodedBody::encode(&(role,))?)
            }
            "GetLocalizedRoleName" => {
                let name = self.node.localized_role_name().map_err(self.map_err())?;
                Ok(EncodedBody::encode(&(name,))?)
            }
            "GetState" => Ok(EncodedBody::encode(&(self.node.state(),))?),
            "GetAttributes" => {
                let attrs = self.node.attributes().map_err(self.map_err())?;
                Ok(EncodedBody::encode(&(attrs,))?)
            }
            "GetApplication" => {
                Ok(EncodedBody::encode(&(ObjectId::Root.to_address(&self.bus_name),))?)
            }
            "GetInterfaces" => {
                let ifaces = self.node.interfaces().map_err(self.map_err())?;
                Ok(EncodedBody::encode(&(ifaces,))?)
            }
            other => Err(MethodError::unknown_method(other)),
        }
    }
}

pub(crate) struct RootAccessibleInterface {
    bus_name: String,
    root: PlatformRoot,
    desktop: Arc<OnceLock<ObjectAddress>>,
}

impl RootAccessibleInterface {
    pub(crate) fn new(
        bus_name: String,
        root: PlatformRoot,
        desktop: Arc<OnceLock<ObjectAddress>>,
    ) -> Self {
        Self { bus_name, root, desktop }
    }
}

impl Interface for RootAccessibleInterface {
    fn name(&self) -> &'static str {
        "org.a11y.atspi.Accessible"
    }

    dbus_properties!(
        self,
        get: {
            "Name": "s" => self.root.name().map_err(map_root_error),
            "Description": "s" => self.root.description().map_err(map_root_error),
            "Parent": "(so)" => Ok::<_, MethodError>(self.desktop.get().cloned().unwrap_or_default()),
            "ChildCount": "i" => self.root.child_count().map_err(map_root_error),
            "Locale": "s" => Ok::<_, MethodError>(""),
            "AccessibleId": "s" => Ok::<_, MethodError>(""),
        }
    );

    fn expected_method_signature(&self, member: &str) -> Option<&'static str> {
        match member {
            "GetChildAtIndex" => Some("i"),
            "GetChildren"
            | "GetIndexInParent"
            | "GetRelationSet"
            | "GetRole"
            | "GetState"
            | "GetApplication"
            | "GetInterfaces" => Some(""),
            _ => None,
        }
    }

    fn introspect_methods(&self, out: &mut String) {
        out.push_str(r#"    <method name="GetChildAtIndex"><arg type="i" direction="in"/><arg type="(so)" direction="out"/></method>
    <method name="GetChildren"><arg type="a(so)" direction="out"/></method>
    <method name="GetIndexInParent"><arg type="i" direction="out"/></method>
    <method name="GetRelationSet"><arg type="a(ua(so))" direction="out"/></method>
    <method name="GetRole"><arg type="u" direction="out"/></method>
    <method name="GetState"><arg type="au" direction="out"/></method>
    <method name="GetApplication"><arg type="(so)" direction="out"/></method>
    <method name="GetInterfaces"><arg type="as" direction="out"/></method>
"#);
    }

    fn call(
        &self,
        _ctx: &CallContext<'_>,
        member: &str,
        args: &mut Decoder<'_>,
    ) -> fdo::Result<EncodedBody> {
        match member {
            "GetChildAtIndex" => {
                let index = args.read_i32()?;
                let index = usize::try_from(index)
                    .map_err(|_| MethodError::invalid_args("Index can't be negative."))?;
                let child = self
                    .root
                    .child_id_at_index(index)
                    .map_err(map_root_error)?
                    .map(|(adapter, node)| ObjectId::Node { adapter, node });
                Ok(EncodedBody::encode(&optional_object_address(&self.bus_name, child))?)
            }
            "GetChildren" => {
                let children: Vec<ObjectAddress> = self
                    .root
                    .map_child_ids(|(adapter, node)| {
                        ObjectId::Node { adapter, node }.to_address(&self.bus_name)
                    })
                    .map_err(map_root_error)?;
                Ok(EncodedBody::encode(&(children,))?)
            }
            "GetIndexInParent" => Ok(EncodedBody::encode(&(self.root.index_in_parent(),))?),
            "GetRelationSet" => {
                let empty: Vec<(RelationType, Vec<ObjectAddress>)> = Vec::new();
                Ok(EncodedBody::encode(&(empty,))?)
            }
            "GetRole" => Ok(EncodedBody::encode(&(self.root.role(),))?),
            "GetState" => Ok(EncodedBody::encode(&(self.root.state(),))?),
            "GetApplication" => {
                Ok(EncodedBody::encode(&(ObjectId::Root.to_address(&self.bus_name),))?)
            }
            "GetInterfaces" => Ok(EncodedBody::encode(&(self.root.interfaces(),))?),
            other => Err(MethodError::unknown_method(other)),
        }
    }
}

pub(crate) struct ApplicationInterface(pub(crate) PlatformRoot);

impl Interface for ApplicationInterface {
    fn name(&self) -> &'static str {
        "org.a11y.atspi.Application"
    }

    dbus_properties!(
        self,
        get: {
            "ToolkitName": "s" => self.0.toolkit_name().map_err(map_root_error),
            "Version": "s" => self.0.toolkit_version().map_err(map_root_error),
            "AtspiVersion": "s" => Ok::<_, MethodError>("2.1"),
            "Id": "i" => self.0.id().map_err(map_root_error),
        },
        set: {
            "Id": Value::I32(id) => self.0.set_id(id).map_err(map_root_error),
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