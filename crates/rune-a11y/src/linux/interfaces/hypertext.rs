//! `org.a11y.atspi.Hypertext` interface exposing embedded-link counts, link object references,
//! and Unicode-scalar character-offset lookups (matching `at-spi2-core`'s `Hypertext.xml`).

use rune_dbus::{CallContext, Decoder, EncodedBody, Interface, MethodError, fdo};

use super::super::node::PlatformNode;
use super::super::wire::{Error, ObjectId};
use super::{map_node_error, optional_object_address};

pub(crate) struct HypertextInterface {
    bus_name: String,
    node: PlatformNode,
}

impl HypertextInterface {
    pub(crate) fn new(bus_name: String, node: PlatformNode) -> Self {
        Self { bus_name, node }
    }

    fn map_err(&self) -> impl '_ + FnOnce(Error) -> MethodError {
        |error| map_node_error(&self.node, error)
    }

    pub(crate) fn dispatch(
        &self,
        member: &str,
        args: &mut Decoder<'_>,
    ) -> fdo::Result<EncodedBody> {
        match member {
            "GetNLinks" => {
                let count = self.node.hypertext_n_links().map_err(self.map_err())?;
                Ok(EncodedBody::encode(&(count,))?)
            }
            "GetLink" => {
                let index = args.read_i32()?;
                let object = self
                    .node
                    .hypertext_link(index)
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
            "GetLinkIndex" => {
                let offset = args.read_i32()?;
                let idx = self
                    .node
                    .hypertext_link_index(offset)
                    .map_err(self.map_err())?;
                Ok(EncodedBody::encode(&(idx,))?)
            }
            other => Err(MethodError::unknown_method(other)),
        }
    }
}

impl Interface for HypertextInterface {
    fn name(&self) -> &'static str {
        "org.a11y.atspi.Hypertext"
    }

    fn expected_method_signature(&self, member: &str) -> Option<&'static str> {
        match member {
            "GetNLinks" => Some(""),
            "GetLink" | "GetLinkIndex" => Some("i"),
            _ => None,
        }
    }

    fn introspect_methods(&self, out: &mut String) {
        out.push_str(
            r#"    <method name="GetNLinks"><arg type="i" direction="out"/></method>
    <method name="GetLink"><arg name="linkIndex" type="i" direction="in"/><arg type="(so)" direction="out"/></method>
    <method name="GetLinkIndex"><arg name="characterIndex" type="i" direction="in"/><arg type="i" direction="out"/></method>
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
