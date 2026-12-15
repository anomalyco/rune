//! Direct AT-SPI2 D-Bus connection, object-server interface registration, and signal emission
//! using `zbus 5` with zero `atspi` / `atspi-proxies` dependency.

use rune_core::env::var;
use std::sync::{Arc, OnceLock};

use async_executor::{Executor, Task};
use serde::Serialize;
use zbus::connection::Builder;
use zbus::names::{BusName, InterfaceName, MemberName, OwnedUniqueName};
use zbus::{Address, Connection, Proxy, Result};
use zvariant::{ObjectPath, Str, Type, Value};

use crate::model::NodeId;

use super::context::get_or_init_app_context;
use super::interfaces::{
    ActionInterface, ApplicationInterface, CacheInterface, ComponentInterface, DocumentInterface,
    EditableTextInterface, HyperlinkInterface, ImageInterface, NodeAccessibleInterface,
    RootAccessibleInterface, SelectionInterface, TableCellInterface, TextInterface, ValueInterface,
    cache_item_for_node,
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

pub(crate) struct Bus {
    conn: Connection,
    _task: Task<()>,
    desktop: Arc<OnceLock<ObjectAddress>>,
}

impl Bus {
    pub(crate) async fn new(session_bus: &Connection, executor: &Executor<'_>) -> Result<Self> {
        let address = match var("AT_SPI_BUS_ADDRESS") {
            Some(address) if !address.is_empty() => address,
            _ => {
                let bus_proxy = zbus::proxy::Builder::<Proxy<'static>>::new(session_bus)
                    .destination(A11Y_BUS_DEST)?
                    .path(A11Y_BUS_PATH)?
                    .interface(A11Y_BUS_IFACE)?
                    .cache_properties(zbus::proxy::CacheProperties::No)
                    .build()
                    .await?;
                bus_proxy.call::<_, _, String>("GetAddress", &()).await?
            }
        };
        let address: Address = address.as_str().try_into()?;
        let conn = Builder::address(address)?
            .internal_executor(false)
            .build()
            .await?;
        let conn_copy = conn.clone();
        let _task = executor.spawn(async move {
            loop {
                conn_copy.executor().tick().await;
            }
        });
        let mut bus = Self {
            conn,
            _task,
            desktop: Arc::new(OnceLock::new()),
        };
        bus.register_root_node().await?;
        Ok(bus)
    }

    fn unique_name(&self) -> &OwnedUniqueName {
        self.conn.unique_name().unwrap()
    }

    async fn register_root_node(&mut self) -> Result<()> {
        let node = PlatformRoot::new(get_or_init_app_context());
        let path = ObjectId::Root.path();

        if self
            .conn
            .object_server()
            .at(path.clone(), ApplicationInterface(node.clone()))
            .await?
        {
            let socket_proxy = zbus::proxy::Builder::<Proxy<'static>>::new(&self.conn)
                .destination(REGISTRY_DEST)?
                .path(SOCKET_PATH)?
                .interface(SOCKET_IFACE)?
                .cache_properties(zbus::proxy::CacheProperties::No)
                .build()
                .await?;
            let root_path: ObjectPath<'_> = path.as_ref();
            let plug = (self.unique_name().as_str(), root_path);
            let desktop: ObjectAddress = socket_proxy.call("Embed", &(plug,)).await?;
            drop(self.desktop.set(desktop));

            self.conn
                .object_server()
                .at(
                    path,
                    RootAccessibleInterface::new(
                        self.unique_name().to_owned(),
                        node.clone(),
                        Arc::clone(&self.desktop),
                    ),
                )
                .await?;

            self.conn
                .object_server()
                .at(
                    cache_path(),
                    CacheInterface::new(
                        self.unique_name().to_owned(),
                        node,
                        Arc::clone(&self.desktop),
                    ),
                )
                .await?;
        }
        Ok(())
    }

    pub(crate) async fn register_interfaces(
        &self,
        node: PlatformNode,
        new_interfaces: InterfaceSet,
    ) -> Result<()> {
        let path = ObjectId::Node {
            adapter: node.adapter_id(),
            node: node.id(),
        }
        .path();
        let bus_name = self.unique_name().to_owned();
        if new_interfaces.contains(Interface::Accessible) {
            self.register_interface(
                &path,
                NodeAccessibleInterface::new(bus_name.clone(), node.clone()),
            )
            .await?;
        }
        if new_interfaces.contains(Interface::Action) {
            self.register_interface(&path, ActionInterface::new(node.clone()))
                .await?;
        }
        if new_interfaces.contains(Interface::Component) {
            self.register_interface(
                &path,
                ComponentInterface::new(bus_name.clone(), node.clone()),
            )
            .await?;
        }
        if new_interfaces.contains(Interface::Document) {
            self.register_interface(&path, DocumentInterface::new(node.clone()))
                .await?;
        }
        if new_interfaces.contains(Interface::EditableText) {
            self.register_interface(&path, EditableTextInterface::new(node.clone()))
                .await?;
        }
        if new_interfaces.contains(Interface::Hyperlink) {
            self.register_interface(
                &path,
                HyperlinkInterface::new(bus_name.clone(), node.clone()),
            )
            .await?;
        }
        if new_interfaces.contains(Interface::Image) {
            self.register_interface(&path, ImageInterface::new(node.clone()))
                .await?;
        }
        if new_interfaces.contains(Interface::Selection) {
            self.register_interface(
                &path,
                SelectionInterface::new(bus_name.clone(), node.clone()),
            )
            .await?;
        }
        if new_interfaces.contains(Interface::Text) {
            self.register_interface(&path, TextInterface::new(node.clone()))
                .await?;
        }
        if new_interfaces.contains(Interface::TableCell) {
            self.register_interface(
                &path,
                TableCellInterface::new(bus_name.clone(), node.clone()),
            )
            .await?;
        }
        if new_interfaces.contains(Interface::Value) {
            self.register_interface(&path, ValueInterface::new(node.clone()))
                .await?;
        }
        Ok(())
    }

    async fn register_interface<T>(&self, path: &str, interface: T) -> Result<bool>
    where
        T: zbus::object_server::Interface,
    {
        map_or_ignoring_recoverable_error(
            self.conn.object_server().at(path, interface).await,
            false,
            |result| result,
        )
    }

    pub(crate) async fn unregister_interfaces(
        &self,
        adapter_id: usize,
        node_id: NodeId,
        old_interfaces: InterfaceSet,
    ) -> Result<()> {
        let path = ObjectId::Node {
            adapter: adapter_id,
            node: node_id,
        }
        .path();
        if old_interfaces.contains(Interface::Accessible) {
            self.unregister_interface::<NodeAccessibleInterface>(&path)
                .await?;
        }
        if old_interfaces.contains(Interface::Action) {
            self.unregister_interface::<ActionInterface>(&path).await?;
        }
        if old_interfaces.contains(Interface::Component) {
            self.unregister_interface::<ComponentInterface>(&path)
                .await?;
        }
        if old_interfaces.contains(Interface::Document) {
            self.unregister_interface::<DocumentInterface>(&path)
                .await?;
        }
        if old_interfaces.contains(Interface::EditableText) {
            self.unregister_interface::<EditableTextInterface>(&path)
                .await?;
        }
        if old_interfaces.contains(Interface::Hyperlink) {
            self.unregister_interface::<HyperlinkInterface>(&path)
                .await?;
        }
        if old_interfaces.contains(Interface::Image) {
            self.unregister_interface::<ImageInterface>(&path).await?;
        }
        if old_interfaces.contains(Interface::Selection) {
            self.unregister_interface::<SelectionInterface>(&path)
                .await?;
        }
        if old_interfaces.contains(Interface::Text) {
            self.unregister_interface::<TextInterface>(&path).await?;
        }
        if old_interfaces.contains(Interface::TableCell) {
            self.unregister_interface::<TableCellInterface>(&path)
                .await?;
        }
        if old_interfaces.contains(Interface::Value) {
            self.unregister_interface::<ValueInterface>(&path).await?;
        }
        Ok(())
    }

    async fn unregister_interface<T>(&self, path: &str) -> Result<bool>
    where
        T: zbus::object_server::Interface,
    {
        map_or_ignoring_recoverable_error(
            self.conn.object_server().remove::<T, _>(path).await,
            false,
            |result| result,
        )
    }

    pub(crate) async fn emit_object_event(
        &self,
        adapter_id: usize,
        target: NodeIdOrRoot,
        event: ObjectEvent,
    ) -> Result<()> {
        let target = match target {
            NodeIdOrRoot::Node(node) => ObjectId::Node {
                adapter: adapter_id,
                node,
            },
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
        match event {
            ObjectEvent::ActiveDescendantChanged(child) => {
                let child = ObjectId::Node {
                    adapter: adapter_id,
                    node: child,
                };
                let body = EventBody {
                    any_data: child.to_address(self.unique_name().inner()).into(),
                    ..EventBody::default()
                };
                self.emit_event(target, interface, signal, body).await
            }
            ObjectEvent::Announcement(message, politeness) => {
                let body = EventBody {
                    detail1: politeness as i32,
                    any_data: message.into(),
                    ..EventBody::default()
                };
                self.emit_event(target, interface, signal, body).await
            }
            ObjectEvent::BoundsChanged(bounds) => {
                let body = EventBody {
                    any_data: Value::from(bounds),
                    ..EventBody::default()
                };
                self.emit_event(target, interface, signal, body).await
            }
            ObjectEvent::CaretMoved(offset) => {
                let body = EventBody {
                    detail1: offset,
                    ..EventBody::default()
                };
                self.emit_event(target, interface, signal, body).await
            }
            ObjectEvent::ChildAdded(index, child) => {
                let child = ObjectId::Node {
                    adapter: adapter_id,
                    node: child,
                };
                let body = EventBody {
                    kind: "add",
                    detail1: index as i32,
                    any_data: child.to_address(self.unique_name().inner()).into(),
                    ..EventBody::default()
                };
                self.emit_event(target, interface, signal, body).await
            }
            ObjectEvent::ChildRemoved(child) => {
                let child = ObjectId::Node {
                    adapter: adapter_id,
                    node: child,
                };
                let body = EventBody {
                    kind: "remove",
                    detail1: -1,
                    any_data: child.to_address(self.unique_name().inner()).into(),
                    ..EventBody::default()
                };
                self.emit_event(target, interface, signal, body).await
            }
            ObjectEvent::PropertyChanged(property) => {
                let kind = match property {
                    Property::Name(_) => "accessible-name",
                    Property::Description(_) => "accessible-description",
                    Property::Parent(_) => "accessible-parent",
                    Property::Role(_) => "accessible-role",
                    Property::Value(_) => "accessible-value",
                };
                let any_data = match property {
                    Property::Name(value) | Property::Description(value) => {
                        Str::from(value).into()
                    }
                    Property::Parent(parent) => {
                        let parent = match parent {
                            NodeIdOrRoot::Node(node) => ObjectId::Node {
                                adapter: adapter_id,
                                node,
                            },
                            NodeIdOrRoot::Root => ObjectId::Root,
                        };
                        parent.to_address(self.unique_name().inner()).into()
                    }
                    Property::Role(value) => Value::U32(value as u32),
                    Property::Value(value) => Value::F64(value),
                };
                let body = EventBody {
                    kind,
                    any_data,
                    ..EventBody::default()
                };
                self.emit_event(target, interface, signal, body).await
            }
            ObjectEvent::SelectionChanged | ObjectEvent::TextSelectionChanged => {
                self.emit_event(target, interface, signal, EventBody::default())
                    .await
            }
            ObjectEvent::StateChanged(state, value) => {
                let body = EventBody {
                    kind: state.to_static_str(),
                    detail1: i32::from(value),
                    ..EventBody::default()
                };
                self.emit_event(target, interface, signal, body).await
            }
            ObjectEvent::TextInserted {
                start_index,
                length,
                content,
            } => {
                let body = EventBody {
                    kind: "insert",
                    detail1: start_index,
                    detail2: length,
                    any_data: content.into(),
                    ..EventBody::default()
                };
                self.emit_event(target, interface, signal, body).await
            }
            ObjectEvent::TextRemoved {
                start_index,
                length,
                content,
            } => {
                let body = EventBody {
                    kind: "delete",
                    detail1: start_index,
                    detail2: length,
                    any_data: content.into(),
                    ..EventBody::default()
                };
                self.emit_event(target, interface, signal, body).await
            }
        }
    }

    pub(crate) async fn emit_window_event(
        &self,
        adapter_id: usize,
        target: NodeId,
        window_name: String,
        event: WindowEvent,
    ) -> Result<()> {
        let target = ObjectId::Node {
            adapter: adapter_id,
            node: target,
        };
        let signal = match event {
            WindowEvent::Activated => "Activate",
            WindowEvent::Deactivated => "Deactivate",
        };
        let body = EventBody {
            any_data: window_name.into(),
            ..EventBody::default()
        };
        self.emit_event(target, "org.a11y.atspi.Event.Window", signal, body)
            .await
    }

    pub(crate) async fn emit_document_event(
        &self,
        adapter_id: usize,
        target: NodeId,
        event: DocumentEvent,
    ) -> Result<()> {
        let target = ObjectId::Node {
            adapter: adapter_id,
            node: target,
        };
        let signal = match event {
            DocumentEvent::LoadComplete => "LoadComplete",
        };
        self.emit_event(
            target,
            "org.a11y.atspi.Event.Document",
            signal,
            EventBody::default(),
        )
        .await
    }

    pub(crate) async fn emit_cache_add(&self, node: PlatformNode) -> Result<()> {
        let Ok(item) = cache_item_for_node(self.unique_name().inner(), &node) else {
            return Ok(());
        };
        self.emit_cache_signal("AddAccessible", &item).await
    }

    pub(crate) async fn emit_cache_remove(&self, adapter_id: usize, node_id: NodeId) -> Result<()> {
        let reference = ObjectId::Node {
            adapter: adapter_id,
            node: node_id,
        }
        .to_address(self.unique_name().inner());
        self.emit_cache_signal("RemoveAccessible", &reference).await
    }

    async fn emit_cache_signal<B>(&self, signal_name: &str, body: &B) -> Result<()>
    where
        B: Serialize + Type,
    {
        map_or_ignoring_recoverable_error(
            self.conn
                .emit_signal(
                    Option::<BusName<'_>>::None,
                    cache_path(),
                    InterfaceName::from_str_unchecked("org.a11y.atspi.Cache"),
                    MemberName::from_str_unchecked(signal_name),
                    &(body,),
                )
                .await,
            (),
            |_| (),
        )
    }

    async fn emit_event(
        &self,
        target: ObjectId,
        interface: &str,
        signal_name: &str,
        body: EventBody<'_>,
    ) -> Result<()> {
        map_or_ignoring_recoverable_error(
            self.conn
                .emit_signal(
                    Option::<BusName<'_>>::None,
                    target.path(),
                    InterfaceName::from_str_unchecked(interface),
                    MemberName::from_str_unchecked(signal_name),
                    &body,
                )
                .await,
            (),
            |_| (),
        )
    }
}

pub(crate) fn zbus_error_is_unrecoverable(error: &zbus::Error) -> bool {
    matches!(
        error,
        zbus::Error::InterfaceExists(..) | zbus::Error::MissingParameter(..)
    )
}

pub(crate) fn map_or_ignoring_recoverable_error<T, U, F>(
    result: Result<T>,
    default: U,
    f: F,
) -> Result<U>
where
    F: FnOnce(T) -> U,
{
    match result {
        Ok(result) => Ok(f(result)),
        Err(error) if zbus_error_is_unrecoverable(&error) => Err(error),
        Err(_) => Ok(default),
    }
}