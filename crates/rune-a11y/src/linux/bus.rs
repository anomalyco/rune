//! Direct synchronous AT-SPI2 D-Bus connection, object-server interface registration, and signal
//! emission using `rune-dbus`.

use std::sync::{Arc, OnceLock};
use std::time::Duration;

use rune_core::env::var;
use rune_dbus::{Connection, DbusEncode, Result, Value};

use crate::model::NodeId;

use super::context::get_or_init_app_context;
use super::interfaces::{
    ActionInterface, ApplicationInterface, CacheInterface, CollectionInterface, ComponentInterface,
    DocumentInterface, EditableTextInterface, HyperlinkInterface, HypertextInterface,
    ImageInterface, NodeAccessibleInterface, RootAccessibleInterface, SelectionInterface,
    TableCellInterface, TableInterface, TextInterface, ValueInterface, cache_item_for_node,
};
use super::node::{PlatformNode, PlatformRoot};
use super::wire::{
    DocumentEvent, EventBody, Interface, InterfaceSet, NodeIdOrRoot, ObjectAddress, ObjectEvent,
    ObjectId, Property, WindowEvent, cache_path,
};

const A11Y_BUS_DEST: &str = "org.a11y.Bus";
const A11Y_BUS_PATH: &str = "/org/a11y/bus";
const A11Y_BUS_IFACE: &str = "org.a11y.Bus";
const REGISTRY_DEST: &str = "org.a11y.atspi.Registry";
const SOCKET_PATH: &str = "/org/a11y/atspi/accessible/root";
const SOCKET_IFACE: &str = "org.a11y.atspi.Socket";
pub(crate) const RPC_TIMEOUT: Duration = Duration::from_secs(5);

pub(crate) struct Bus {
    conn: Connection,
    desktop: Arc<OnceLock<ObjectAddress>>,
}

impl Bus {
    pub(crate) fn new(session_bus: &Connection) -> Result<Self> {
        let address = match var("AT_SPI_BUS_ADDRESS") {
            Some(address) if !address.is_empty() => address,
            _ => session_bus.call::<_, String>(
                Some(A11Y_BUS_DEST),
                A11Y_BUS_PATH,
                Some(A11Y_BUS_IFACE),
                "GetAddress",
                &(),
                RPC_TIMEOUT,
            )?,
        };
        let conn = Connection::connect_address(&address, RPC_TIMEOUT)?;
        let mut bus = Self { conn, desktop: Arc::new(OnceLock::new()) };
        bus.register_root_node()?;
        Ok(bus)
    }

    pub(crate) fn conn(&self) -> &Connection {
        &self.conn
    }

    fn unique_name(&self) -> &str {
        self.conn.unique_name().unwrap_or("")
    }

    fn register_root_node(&mut self) -> Result<()> {
        let node = PlatformRoot::new(get_or_init_app_context());
        let path = ObjectId::Root.path();

        if self.conn.serve_at(path.as_str(), ApplicationInterface(node.clone())) {
            let plug = (self.unique_name(), path.clone());
            // `at-spi2-registryd` calls `Properties.Set("org.a11y.atspi.Application", "Id", id)`
            // re-entrantly on our connection before replying to `Embed`; `Connection::call`
            // dispatches that incoming `METHOD_CALL` through `ObjectServer` automatically.
            let desktop: ObjectAddress = self.conn.call(
                Some(REGISTRY_DEST),
                SOCKET_PATH,
                Some(SOCKET_IFACE),
                "Embed",
                &(plug,),
                RPC_TIMEOUT,
            )?;
            drop(self.desktop.set(desktop));

            let bus_name = self.unique_name().to_owned();
            self.conn.serve_at(
                path.as_str(),
                RootAccessibleInterface::new(bus_name.clone(), node.clone(), Arc::clone(&self.desktop)),
            );
            self.conn.serve_at(
                cache_path().as_str(),
                CacheInterface::new(bus_name, node, Arc::clone(&self.desktop)),
            );
        }
        Ok(())
    }

    pub(crate) fn register_interfaces(&self, node: PlatformNode, new_interfaces: InterfaceSet) {
        let path = ObjectId::Node { adapter: node.adapter_id(), node: node.id() }.path();
        let bus_name = self.unique_name().to_owned();
        if new_interfaces.contains(Interface::Accessible) {
            self.conn.serve_at(path.as_str(), NodeAccessibleInterface::new(bus_name.clone(), node.clone()));
        }
        if new_interfaces.contains(Interface::Action) {
            self.conn.serve_at(path.as_str(), ActionInterface::new(node.clone()));
        }
        if new_interfaces.contains(Interface::Collection) {
            self.conn.serve_at(
                path.as_str(),
                CollectionInterface::new(bus_name.clone(), node.clone()),
            );
        }
        if new_interfaces.contains(Interface::Component) {
            self.conn.serve_at(path.as_str(), ComponentInterface::new(bus_name.clone(), node.clone()));
        }
        if new_interfaces.contains(Interface::Document) {
            self.conn.serve_at(path.as_str(), DocumentInterface::new(node.clone()));
        }
        if new_interfaces.contains(Interface::EditableText) {
            self.conn.serve_at(path.as_str(), EditableTextInterface::new(node.clone()));
        }
        if new_interfaces.contains(Interface::Hyperlink) {
            self.conn.serve_at(path.as_str(), HyperlinkInterface::new(bus_name.clone(), node.clone()));
        }
        if new_interfaces.contains(Interface::Hypertext) {
            self.conn.serve_at(
                path.as_str(),
                HypertextInterface::new(bus_name.clone(), node.clone()),
            );
        }
        if new_interfaces.contains(Interface::Image) {
            self.conn.serve_at(path.as_str(), ImageInterface::new(node.clone()));
        }
        if new_interfaces.contains(Interface::Selection) {
            self.conn.serve_at(path.as_str(), SelectionInterface::new(bus_name.clone(), node.clone()));
        }
        if new_interfaces.contains(Interface::Text) {
            self.conn.serve_at(path.as_str(), TextInterface::new(node.clone()));
        }
        if new_interfaces.contains(Interface::Table) {
            self.conn.serve_at(path.as_str(), TableInterface::new(bus_name.clone(), node.clone()));
        }
        if new_interfaces.contains(Interface::TableCell) {
            self.conn.serve_at(path.as_str(), TableCellInterface::new(bus_name.clone(), node.clone()));
        }
        if new_interfaces.contains(Interface::Value) {
            self.conn.serve_at(path.as_str(), ValueInterface::new(node));
        }
    }

    pub(crate) fn unregister_interfaces(
        &self,
        adapter_id: usize,
        node_id: NodeId,
        old_interfaces: InterfaceSet,
    ) {
        let path = ObjectId::Node { adapter: adapter_id, node: node_id }.path();
        let all = [
            Interface::Accessible,
            Interface::Action,
            Interface::Collection,
            Interface::Component,
            Interface::Document,
            Interface::EditableText,
            Interface::Hyperlink,
            Interface::Hypertext,
            Interface::Image,
            Interface::Selection,
            Interface::Text,
            Interface::Table,
            Interface::TableCell,
            Interface::Value,
        ];
        for iface in all {
            if old_interfaces.contains(iface) {
                self.conn.remove_interface(path.as_str(), iface.as_dbus_name());
            }
        }
    }

    pub(crate) fn emit_object_event(
        &self,
        adapter_id: usize,
        target: NodeIdOrRoot,
        event: ObjectEvent,
    ) {
        let target = match target {
            NodeIdOrRoot::Node(node) => ObjectId::Node { adapter: adapter_id, node },
            NodeIdOrRoot::Root => ObjectId::Root,
        };
        let interface = "org.a11y.atspi.Event.Object";
        let signal = match event {
            ObjectEvent::ActiveDescendantChanged(_) => "ActiveDescendantChanged",
            ObjectEvent::Announcement(_, _) => "Announcement",
            ObjectEvent::BoundsChanged(_) => "BoundsChanged",
            ObjectEvent::CaretMoved(_) => "TextCaretMoved",
            ObjectEvent::ChildAdded(_, _) | ObjectEvent::ChildRemoved(_) => "ChildrenChanged",
            ObjectEvent::PropertyChanged(_) => "PropertyChange",
            ObjectEvent::SelectionChanged => "SelectionChanged",
            ObjectEvent::StateChanged(_, _) => "StateChanged",
            ObjectEvent::TextInserted { .. } | ObjectEvent::TextRemoved { .. } => "TextChanged",
            ObjectEvent::TextSelectionChanged => "TextSelectionChanged",
        };
        let body = match event {
            ObjectEvent::ActiveDescendantChanged(child) => EventBody {
                any_data: ObjectId::Node { adapter: adapter_id, node: child }
                    .to_address(self.unique_name())
                    .into(),
                ..EventBody::default()
            },
            ObjectEvent::Announcement(message, politeness) => EventBody {
                detail1: politeness as i32,
                any_data: message.into(),
                ..EventBody::default()
            },
            ObjectEvent::BoundsChanged(bounds) => EventBody {
                any_data: bounds.into(),
                ..EventBody::default()
            },
            ObjectEvent::CaretMoved(offset) => EventBody {
                detail1: offset,
                ..EventBody::default()
            },
            ObjectEvent::ChildAdded(index, child) => EventBody {
                kind: "add",
                detail1: index as i32,
                any_data: ObjectId::Node { adapter: adapter_id, node: child }
                    .to_address(self.unique_name())
                    .into(),
                ..EventBody::default()
            },
            ObjectEvent::ChildRemoved(child) => EventBody {
                kind: "remove",
                detail1: -1,
                any_data: ObjectId::Node { adapter: adapter_id, node: child }
                    .to_address(self.unique_name())
                    .into(),
                ..EventBody::default()
            },
            ObjectEvent::PropertyChanged(property) => {
                let kind = match property {
                    Property::Name(_) => "accessible-name",
                    Property::Description(_) => "accessible-description",
                    Property::Parent(_) => "accessible-parent",
                    Property::Role(_) => "accessible-role",
                    Property::Value(_) | Property::ValueText(_) => "accessible-value",
                };
                let any_data = match property {
                    Property::Name(value)
                    | Property::Description(value)
                    | Property::ValueText(value) => Value::Str(value),
                    Property::Parent(parent) => {
                        let parent = match parent {
                            NodeIdOrRoot::Node(node) => ObjectId::Node { adapter: adapter_id, node },
                            NodeIdOrRoot::Root => ObjectId::Root,
                        };
                        parent.to_address(self.unique_name()).into()
                    }
                    Property::Role(value) => Value::U32(value as u32),
                    Property::Value(value) => Value::F64(value),
                };
                EventBody { kind, any_data, ..EventBody::default() }
            }
            ObjectEvent::SelectionChanged | ObjectEvent::TextSelectionChanged => EventBody::default(),
            ObjectEvent::StateChanged(state, value) => EventBody {
                kind: state.to_static_str(),
                detail1: i32::from(value),
                ..EventBody::default()
            },
            ObjectEvent::TextInserted { start_index, length, content } => EventBody {
                kind: "insert",
                detail1: start_index,
                detail2: length,
                any_data: content.into(),
                ..EventBody::default()
            },
            ObjectEvent::TextRemoved { start_index, length, content } => EventBody {
                kind: "delete",
                detail1: start_index,
                detail2: length,
                any_data: content.into(),
                ..EventBody::default()
            },
        };
        self.emit_event(target, interface, signal, body);
    }

    pub(crate) fn emit_window_event(
        &self,
        adapter_id: usize,
        target: NodeId,
        window_name: String,
        event: WindowEvent,
    ) {
        let target = ObjectId::Node { adapter: adapter_id, node: target };
        let signal = match event {
            WindowEvent::Activated => "Activate",
            WindowEvent::Deactivated => "Deactivate",
        };
        let body = EventBody { any_data: window_name.into(), ..EventBody::default() };
        self.emit_event(target, "org.a11y.atspi.Event.Window", signal, body);
    }

    pub(crate) fn emit_document_event(
        &self,
        adapter_id: usize,
        target: NodeId,
        event: DocumentEvent,
    ) {
        let target = ObjectId::Node { adapter: adapter_id, node: target };
        let signal = match event {
            DocumentEvent::LoadComplete => "LoadComplete",
        };
        self.emit_event(target, "org.a11y.atspi.Event.Document", signal, EventBody::default());
    }

    pub(crate) fn emit_cache_add(&self, node: PlatformNode) {
        let Ok(item) = cache_item_for_node(self.unique_name(), &node) else {
            return;
        };
        self.emit_cache_signal("AddAccessible", &item);
    }

    pub(crate) fn emit_cache_remove(&self, adapter_id: usize, node_id: NodeId) {
        let reference = ObjectId::Node { adapter: adapter_id, node: node_id }
            .to_address(self.unique_name());
        self.emit_cache_signal("RemoveAccessible", &reference);
    }

    fn emit_cache_signal<B: DbusEncode>(&self, signal_name: &str, body: &B) {
        drop(self.conn.emit_signal(
            None,
            cache_path().as_str(),
            "org.a11y.atspi.Cache",
            signal_name,
            &(body,),
        ));
    }

    fn emit_event(
        &self,
        target: ObjectId,
        interface: &str,
        signal_name: &str,
        body: EventBody<'_>,
    ) {
        drop(self.conn.emit_signal(None, target.path().as_str(), interface, signal_name, &body));
    }
}