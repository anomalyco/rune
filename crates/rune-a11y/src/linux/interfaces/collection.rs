//! `org.a11y.atspi.Collection` interface exposing `MatchRule`-based structural queries
//! (`GetMatches`, `GetMatchesTo`, `GetMatchesFrom`), `GetActiveDescendant`, and the read-only
//! `version` property (matching `at-spi2-core`'s `xml/Collection.xml`).

use rune_dbus::{
    CallContext, DbusDecode, Decoder, EncodedBody, Interface, MethodError, ObjectPath,
    dbus_properties, fdo,
};

use crate::model::NodeId;

use super::super::collection::{MatchRule, SortOrder, TreeTraversalType};
use super::super::node::PlatformNode;
use super::super::wire::{Error, ObjectAddress, ObjectId};
use super::{map_node_error, optional_object_address};

pub(crate) struct CollectionInterface {
    bus_name: String,
    node: PlatformNode,
}

impl CollectionInterface {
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

    fn current_node_id(&self, path: &ObjectPath) -> Option<NodeId> {
        match ObjectId::from_path(path.as_str())? {
            ObjectId::Node { adapter, node } if adapter == self.node.adapter_id() => Some(node),
            _ => None,
        }
    }

    pub(crate) fn dispatch(
        &self,
        member: &str,
        args: &mut Decoder<'_>,
    ) -> fdo::Result<EncodedBody> {
        match member {
            "GetMatches" => {
                let rule = MatchRule::decode(args)?;
                let sortby = SortOrder::decode(args)?;
                let count = args.read_i32()?;
                let traverse = args.read_bool()?;
                let nodes = self
                    .node
                    .collection_matches(&rule, sortby, count, traverse)
                    .map_err(self.map_err())?;
                Ok(EncodedBody::encode(&(self.map_nodes(nodes),))?)
            }
            "GetMatchesTo" => {
                let current_path = args.read_object_path()?;
                let rule = MatchRule::decode(args)?;
                let sortby = SortOrder::decode(args)?;
                let tree = TreeTraversalType::decode(args)?;
                let limit_scope = args.read_bool()?;
                let count = args.read_i32()?;
                let traverse = args.read_bool()?;
                let current_id = self
                    .current_node_id(&current_path)
                    .ok_or_else(|| MethodError::unknown_object(current_path.as_str()))?;
                let nodes = self
                    .node
                    .collection_matches_to(
                        current_id,
                        &rule,
                        sortby,
                        tree,
                        limit_scope,
                        count,
                        traverse,
                    )
                    .map_err(self.map_err())?
                    .ok_or_else(|| MethodError::unknown_object(current_path.into_inner()))?;
                Ok(EncodedBody::encode(&(self.map_nodes(nodes),))?)
            }
            "GetMatchesFrom" => {
                let current_path = args.read_object_path()?;
                let rule = MatchRule::decode(args)?;
                let sortby = SortOrder::decode(args)?;
                let tree = TreeTraversalType::decode(args)?;
                let count = args.read_i32()?;
                let traverse = args.read_bool()?;
                let current_id = self
                    .current_node_id(&current_path)
                    .ok_or_else(|| MethodError::unknown_object(current_path.as_str()))?;
                let nodes = self
                    .node
                    .collection_matches_from(current_id, &rule, sortby, tree, count, traverse)
                    .map_err(self.map_err())?
                    .ok_or_else(|| MethodError::unknown_object(current_path.into_inner()))?;
                Ok(EncodedBody::encode(&(self.map_nodes(nodes),))?)
            }
            "GetActiveDescendant" => {
                let object = self
                    .node
                    .collection_active_descendant()
                    .map_err(self.map_err())?
                    .map(|node| ObjectId::Node {
                        adapter: self.node.adapter_id(),
                        node,
                    });
                Ok(EncodedBody::encode(&optional_object_address(
                    &self.bus_name,
                    object,
                ))?)
            }
            other => Err(MethodError::unknown_method(other)),
        }
    }
}

impl Interface for CollectionInterface {
    fn name(&self) -> &'static str {
        "org.a11y.atspi.Collection"
    }

    dbus_properties!(
        self,
        get: {
            "version": "u" => self.node.collection_version().map_err(self.map_err()),
        }
    );

    fn expected_method_signature(&self, member: &str) -> Option<&'static str> {
        match member {
            "GetMatches" => Some("(aiia{ss}iaiiasib)uib"),
            "GetMatchesTo" => Some("o(aiia{ss}iaiiasib)uubib"),
            "GetMatchesFrom" => Some("o(aiia{ss}iaiiasib)uuib"),
            "GetActiveDescendant" => Some(""),
            _ => None,
        }
    }

    fn introspect_methods(&self, out: &mut String) {
        out.push_str(
            r#"    <method name="GetMatches"><arg name="rule" type="(aiia{ss}iaiiasib)" direction="in"/><arg name="sortby" type="u" direction="in"/><arg name="count" type="i" direction="in"/><arg name="traverse" type="b" direction="in"/><arg type="a(so)" direction="out"/></method>
    <method name="GetMatchesTo"><arg name="currentObject" type="o" direction="in"/><arg name="rule" type="(aiia{ss}iaiiasib)" direction="in"/><arg name="sortby" type="u" direction="in"/><arg name="tree" type="u" direction="in"/><arg name="limit_scope" type="b" direction="in"/><arg name="count" type="i" direction="in"/><arg name="traverse" type="b" direction="in"/><arg type="a(so)" direction="out"/></method>
    <method name="GetMatchesFrom"><arg name="currentObject" type="o" direction="in"/><arg name="rule" type="(aiia{ss}iaiiasib)" direction="in"/><arg name="sortby" type="u" direction="in"/><arg name="tree" type="u" direction="in"/><arg name="count" type="i" direction="in"/><arg name="traverse" type="b" direction="in"/><arg type="a(so)" direction="out"/></method>
    <method name="GetActiveDescendant"><arg type="(so)" direction="out"/></method>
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
