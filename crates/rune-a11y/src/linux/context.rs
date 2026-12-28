//! Shared process-level AT-SPI2 application context and lazy synchronous `poll(2)` D-Bus worker
//! thread over `rune-dbus` (zero hidden async reactor threads).

use core::fmt::{self, Debug, Formatter};
use std::sync::{Arc, Mutex, OnceLock, RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::thread;

use rune_dbus::{
    Connection, MatchRule, PollSource, TryRecv, Value, VarDict, WakeReceiver, WakeSender,
    poll_until, wake_channel,
};

use crate::model::NodeId;
use crate::roles::{ActionHandler, ActionRequest, ActivationHandler, DeactivationHandler};
use crate::tree::{A11yTree, SharedA11yTree};

use super::adapter::{AdapterState, EventSink, TreeAdapter};
use super::bus::{Bus, RPC_TIMEOUT};
use super::node::PlatformNode;
use super::wire::{Event, InterfaceSet, NodeIdOrRoot, ObjectEvent, Property, WindowBounds};

const A11Y_BUS_DEST: &str = "org.a11y.Bus";
const MAX_ADAPTER_BATCH: usize = 64;
const A11Y_BUS_PATH: &str = "/org/a11y/bus";
const A11Y_STATUS_IFACE: &str = "org.a11y.Status";
const IS_ENABLED_PROP: &str = "IsEnabled";

pub(crate) trait ActionDispatch: Send + Sync {
    fn do_action(&self, request: ActionRequest);
}

pub(crate) struct ActionHandlerMutex<H: ActionHandler + Send>(Mutex<H>);

impl<H: ActionHandler + Send + 'static> ActionHandlerMutex<H> {
    pub(crate) fn new(inner: H) -> Self {
        Self(Mutex::new(inner))
    }
}

impl<H: ActionHandler + Send> ActionDispatch for ActionHandlerMutex<H> {
    fn do_action(&self, request: ActionRequest) {
        self.0.lock().unwrap().do_action(request);
    }
}

pub(crate) struct AdapterContext {
    pub(crate) app_context: Arc<RwLock<AppContext>>,
    pub(crate) tree: SharedA11yTree,
    pub(crate) action_handler: Arc<dyn ActionDispatch>,
    pub(crate) root_window_bounds: RwLock<WindowBounds>,
}

impl Debug for AdapterContext {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_struct("AdapterContext")
            .field("app_context", &self.app_context)
            .field("tree", &self.tree)
            .field("action_handler", &"ActionDispatch")
            .field("root_window_bounds", &self.root_window_bounds)
            .finish()
    }
}

impl AdapterContext {
    pub(crate) fn with_shared_tree(
        app_context: &Arc<RwLock<AppContext>>,
        tree: SharedA11yTree,
        action_handler: Arc<dyn ActionDispatch>,
        root_window_bounds: WindowBounds,
    ) -> Arc<Self> {
        Arc::new(Self {
            app_context: Arc::clone(app_context),
            tree,
            action_handler,
            root_window_bounds: RwLock::new(root_window_bounds),
        })
    }

    pub(crate) fn read_tree(&self) -> RwLockReadGuard<'_, A11yTree> {
        self.tree.read()
    }

    pub(crate) fn write_tree(&self) -> RwLockWriteGuard<'_, A11yTree> {
        self.tree.write()
    }

    pub(crate) fn read_root_window_bounds(&self) -> RwLockReadGuard<'_, WindowBounds> {
        self.root_window_bounds.read().unwrap()
    }

    pub(crate) fn do_action(&self, request: ActionRequest) {
        self.action_handler.do_action(request);
    }

    pub(crate) fn read_app_context(&self) -> RwLockReadGuard<'_, AppContext> {
        self.app_context.read().unwrap()
    }

    pub(crate) fn write_app_context(&self) -> RwLockWriteGuard<'_, AppContext> {
        self.app_context.write().unwrap()
    }
}

#[derive(Debug)]
pub(crate) struct AppContext {
    pub(crate) name: Option<String>,
    pub(crate) toolkit_name: Option<&'static str>,
    pub(crate) toolkit_version: Option<&'static str>,
    pub(crate) id: Option<i32>,
    pub(crate) adapters: Vec<(usize, Arc<AdapterContext>)>,
}

impl AppContext {
    pub(crate) fn new(name: Option<String>) -> Arc<RwLock<Self>> {
        Arc::new(RwLock::new(Self {
            name,
            toolkit_name: None,
            toolkit_version: None,
            id: None,
            adapters: Vec::new(),
        }))
    }

    pub(crate) fn adapter_index(&self, id: usize) -> Result<usize, usize> {
        self.adapters.binary_search_by(|adapter| adapter.0.cmp(&id))
    }

    pub(crate) fn push_adapter(&mut self, id: usize, context: &Arc<AdapterContext>) {
        let index = self.adapter_index(id).unwrap_or_else(|index| index);
        self.adapters.insert(index, (id, Arc::clone(context)));
    }

    pub(crate) fn remove_adapter(&mut self, id: usize) {
        if let Ok(index) = self.adapter_index(id) {
            self.adapters.remove(index);
        }
    }

    pub(crate) fn set_name(&mut self, name: &str) -> bool {
        if self.name.as_deref() == Some(name) {
            return false;
        }
        self.name = Some(name.to_owned());
        true
    }
}

pub(crate) enum Message {
    AddAdapter {
        id: usize,
        activation_handler: Box<dyn ActivationHandler + Send>,
        deactivation_handler: Box<dyn DeactivationHandler + Send>,
        state: Arc<Mutex<AdapterState>>,
    },
    RemoveAdapter {
        id: usize,
    },
    RegisterInterfaces {
        node: PlatformNode,
        interfaces: InterfaceSet,
    },
    UnregisterInterfaces {
        adapter_id: usize,
        node_id: NodeId,
        interfaces: InterfaceSet,
    },
    EmitEvent {
        adapter_id: usize,
        event: Event,
    },
    EmitCacheAdd {
        node: PlatformNode,
    },
    EmitCacheRemove {
        adapter_id: usize,
        node_id: NodeId,
    },
}

static APP_CONTEXT: OnceLock<Arc<RwLock<AppContext>>> = OnceLock::new();
static MESSAGES: OnceLock<WakeSender<Message>> = OnceLock::new();

fn app_name() -> Option<String> {
    std::env::current_exe().ok().and_then(|path| {
        path.file_name()
            .map(|name| name.to_string_lossy().into_owned())
    })
}

pub(crate) fn get_or_init_app_context<'a>() -> &'a Arc<RwLock<AppContext>> {
    APP_CONTEXT.get_or_init(|| AppContext::new(app_name()))
}

/// Sets the application name reported on the AT-SPI2 root accessible
/// (`/org/a11y/atspi/accessible/root`).
///
/// May be called before or after creating an [`Adapter`](super::Adapter). When the AT-SPI2 worker
/// is already running and the name changes, an `accessible-name` `PropertyChange` signal is queued
/// asynchronously without blocking the caller.
pub fn set_application_name(name: &str) {
    let app_context = get_or_init_app_context();
    let changed = app_context
        .write()
        .unwrap_or_else(|e| e.into_inner())
        .set_name(name);
    if changed && let Some(tx) = MESSAGES.get() {
        drop(tx.send(Message::EmitEvent {
            adapter_id: 0,
            event: Event::Object {
                target: NodeIdOrRoot::Root,
                event: ObjectEvent::PropertyChanged(Property::Name(name.to_owned())),
            },
        }));
    }
}

pub(crate) fn get_or_init_messages() -> WakeSender<Message> {
    MESSAGES
        .get_or_init(|| {
            let (tx, rx) = wake_channel().expect("create AT-SPI2 wakeup channel");
            drop(
                thread::Builder::new()
                    .name("rune-a11y-atspi".into())
                    .spawn(move || {
                        if let Ok(session_bus) = Connection::session() {
                            drop(run_event_loop(session_bus, rx));
                        }
                    }),
            );
            tx
        })
        .clone()
}

struct AdapterEntry {
    id: usize,
    activation_handler: Box<dyn ActivationHandler + Send>,
    deactivation_handler: Box<dyn DeactivationHandler + Send>,
    state: Arc<Mutex<AdapterState>>,
}

fn activate_adapter(entry: &mut AdapterEntry) {
    let mut state = entry.state.lock().unwrap();
    if let AdapterState::Inactive {
        is_window_focused,
        root_window_bounds,
        action_handler,
    } = &*state
    {
        *state = match entry.activation_handler.request_initial_tree() {
            Some(initial_state) => {
                let active = TreeAdapter::new(
                    entry.id,
                    get_or_init_app_context(),
                    EventSink::Channel(get_or_init_messages()),
                    initial_state,
                    *is_window_focused,
                    *root_window_bounds,
                    Arc::clone(action_handler),
                );
                AdapterState::Active(active)
            }
            None => AdapterState::Pending {
                is_window_focused: *is_window_focused,
                root_window_bounds: *root_window_bounds,
                action_handler: Arc::clone(action_handler),
            },
        };
    }
}

fn deactivate_adapter(entry: &mut AdapterEntry) {
    let mut state = entry.state.lock().unwrap();
    match &*state {
        AdapterState::Inactive { .. } => (),
        AdapterState::Pending {
            is_window_focused,
            root_window_bounds,
            action_handler,
        } => {
            *state = AdapterState::Inactive {
                is_window_focused: *is_window_focused,
                root_window_bounds: *root_window_bounds,
                action_handler: Arc::clone(action_handler),
            };
            drop(state);
            entry.deactivation_handler.deactivate_accessibility();
        }
        AdapterState::Active(active) => {
            *state = AdapterState::Inactive {
                is_window_focused: active.is_window_focused(),
                root_window_bounds: active.root_window_bounds(),
                action_handler: active.action_handler(),
            };
            drop(state);
            entry.deactivation_handler.deactivate_accessibility();
        }
    }
}

fn sync_bus_enabled(atspi_bus: &mut Option<Bus>, enabled: bool, session_bus: &Connection) {
    if enabled {
        if atspi_bus.is_none() {
            *atspi_bus = Bus::new(session_bus).ok();
        }
    } else {
        *atspi_bus = None;
    }
}

fn sync_adapters(adapters: &mut [AdapterEntry], atspi_bus: &Option<Bus>) {
    let active = atspi_bus.is_some();
    for entry in adapters {
        if active {
            activate_adapter(entry);
        } else {
            deactivate_adapter(entry);
        }
    }
}

fn read_is_enabled(session_bus: &Connection) -> Option<bool> {
    session_bus
        .get_property::<bool>(
            A11Y_BUS_DEST,
            A11Y_BUS_PATH,
            A11Y_STATUS_IFACE,
            IS_ENABLED_PROP,
            RPC_TIMEOUT,
        )
        .ok()
}

fn run_event_loop(session_bus: Connection, rx: WakeReceiver<Message>) -> rune_dbus::Result<()> {
    let status_rule = MatchRule::signal()
        .sender(A11Y_BUS_DEST)
        .path(A11Y_BUS_PATH)
        .interface("org.freedesktop.DBus.Properties")
        .member("PropertiesChanged");
    let status_sub = session_bus.subscribe(status_rule, RPC_TIMEOUT)?;

    let initial_enabled = read_is_enabled(&session_bus).unwrap_or(false);
    let mut atspi_bus: Option<Bus> = if initial_enabled {
        Bus::new(&session_bus).ok()
    } else {
        None
    };
    let mut adapters: Vec<AdapterEntry> = Vec::new();
    let mut status_open = true;

    loop {
        // 1. Clear wakeup BEFORE draining a bounded batch from `rx` so concurrent UI-thread sends
        // never lose a wake and sustained UI updates cannot starve the D-Bus sockets.
        rx.clear_wakeup();
        let mut drained = 0usize;
        loop {
            if drained >= MAX_ADAPTER_BATCH {
                rx.rearm_wakeup();
                break;
            }
            match rx.try_recv() {
                TryRecv::Item(msg) => {
                    process_adapter_message(&atspi_bus, &mut adapters, msg);
                    drained += 1;
                }
                TryRecv::Empty => break,
                TryRecv::Closed => return Ok(()),
            }
        }

        // 2. Drain any buffered `IsEnabled` `PropertiesChanged` signals on `session_bus`.
        if status_open {
            while let Some(sig) = session_bus.try_next_signal(status_sub) {
            if let Ok((iface, changed, invalidated)) =
                sig.decode_body::<(String, VarDict, Vec<String>)>()
                && iface == A11Y_STATUS_IFACE
            {
                let enabled = if let Some(v) = changed.get(IS_ENABLED_PROP).and_then(Value::as_bool)
                {
                    Some(v)
                } else if invalidated.iter().any(|k| k == IS_ENABLED_PROP) {
                    read_is_enabled(&session_bus)
                } else {
                    None
                };
                if let Some(enabled) = enabled {
                    sync_bus_enabled(&mut atspi_bus, enabled, &session_bus);
                    sync_adapters(&mut adapters, &atspi_bus);
                }
            }
            }
        }

        // 3. Sleep in `poll(2)` across `[rx, session_bus, optional atspi_bus]` with 0% idle CPU.
        let (session_ready, atspi_ready) = {
            let mut sources = [
                PollSource::read(rx.as_fd()),
                PollSource::optional_read(status_open.then(|| session_bus.as_fd())),
                PollSource::optional_read(atspi_bus.as_ref().map(|b| b.conn().as_fd())),
            ];
            poll_until(&mut sources, None)?;
            (sources[1].is_readable(), sources[2].is_readable())
        };

        if status_open && session_ready && session_bus.pump_incoming().is_err() {
            status_open = false;
            atspi_bus = None;
            sync_adapters(&mut adapters, &atspi_bus);
        }
        if atspi_ready
            && let Some(bus) = &atspi_bus
            && bus.conn().pump_incoming().is_err()
        {
            atspi_bus = None;
            sync_adapters(&mut adapters, &atspi_bus);
        }
    }
}

fn process_adapter_message(
    atspi_bus: &Option<Bus>,
    adapters: &mut Vec<AdapterEntry>,
    message: Message,
) {
    match message {
        Message::AddAdapter {
            id,
            activation_handler,
            deactivation_handler,
            state,
        } => {
            let index = adapters
                .binary_search_by(|entry| entry.id.cmp(&id))
                .unwrap_or_else(|index| index);
            adapters.insert(
                index,
                AdapterEntry {
                    id,
                    activation_handler,
                    deactivation_handler,
                    state,
                },
            );
            if atspi_bus.is_some() {
                activate_adapter(&mut adapters[index]);
            }
        }
        Message::RemoveAdapter { id } => {
            if let Ok(index) = adapters.binary_search_by(|entry| entry.id.cmp(&id)) {
                adapters.remove(index);
            }
        }
        Message::RegisterInterfaces { node, interfaces } => {
            if let Some(bus) = atspi_bus {
                bus.register_interfaces(node, interfaces);
            }
        }
        Message::UnregisterInterfaces {
            adapter_id,
            node_id,
            interfaces,
        } => {
            if let Some(bus) = atspi_bus {
                bus.unregister_interfaces(adapter_id, node_id, interfaces);
            }
        }
        Message::EmitEvent {
            adapter_id,
            event: Event::Object { target, event },
        } => {
            if let Some(bus) = atspi_bus {
                bus.emit_object_event(adapter_id, target, event);
            }
        }
        Message::EmitEvent {
            adapter_id,
            event:
                Event::Window {
                    target,
                    name,
                    event,
                },
        } => {
            if let Some(bus) = atspi_bus {
                bus.emit_window_event(adapter_id, target, name, event);
            }
        }
        Message::EmitEvent {
            adapter_id,
            event: Event::Document { target, event },
        } => {
            if let Some(bus) = atspi_bus {
                bus.emit_document_event(adapter_id, target, event);
            }
        }
        Message::EmitEvent {
            event: Event::Cache(_),
            ..
        } => unreachable!("cache events are sent as EmitCacheAdd/EmitCacheRemove"),
        Message::EmitCacheAdd { node } => {
            if let Some(bus) = atspi_bus {
                bus.emit_cache_add(node);
            }
        }
        Message::EmitCacheRemove {
            adapter_id,
            node_id,
        } => {
            if let Some(bus) = atspi_bus {
                bus.emit_cache_remove(adapter_id, node_id);
            }
        }
    }
}