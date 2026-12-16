//! Shared process-level AT-SPI2 application context and lazy D-Bus worker thread (`async-io` +
//! `async-executor` + `futures-lite`, zero `tokio` or `futures-util`).

use core::fmt::{self, Debug, Formatter};
use core::pin::pin;
use std::sync::{Arc, Mutex, OnceLock, RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::thread;

use async_channel::{Receiver, Sender};
use async_executor::Executor;
use futures_lite::{StreamExt, future};
use zbus::connection::Builder;
use zbus::proxy::PropertyChanged;
use zbus::{Connection, Proxy};

use crate::model::NodeId;
use crate::roles::{ActionHandler, ActionRequest, ActivationHandler, DeactivationHandler};
use crate::tree::{A11yTree, SharedA11yTree};

use super::adapter::{AdapterState, EventSink, TreeAdapter};
use super::bus::{Bus, map_or_ignoring_recoverable_error, zbus_error_is_unrecoverable};
use super::node::PlatformNode;
use super::wire::{Event, InterfaceSet, WindowBounds};

const A11Y_BUS_DEST: &str = "org.a11y.Bus";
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
static MESSAGES: OnceLock<Sender<Message>> = OnceLock::new();

fn app_name() -> Option<String> {
    std::env::current_exe().ok().and_then(|path| {
        path.file_name()
            .map(|name| name.to_string_lossy().into_owned())
    })
}

pub(crate) fn get_or_init_app_context<'a>() -> &'a Arc<RwLock<AppContext>> {
    APP_CONTEXT.get_or_init(|| AppContext::new(app_name()))
}

pub(crate) fn get_or_init_messages() -> Sender<Message> {
    MESSAGES
        .get_or_init(|| {
            let (tx, rx) = async_channel::unbounded();
            drop(
                thread::Builder::new()
                    .name("rune-a11y-atspi".into())
                    .spawn(move || {
                        let executor = Executor::new();
                        async_io::block_on(executor.run(async {
                            if let Ok(builder) = Builder::session()
                                && let Ok(session_bus) = builder.internal_executor(false).build().await
                                && let Err(error) = run_event_loop(&executor, session_bus, rx).await
                                && zbus_error_is_unrecoverable(&error)
                            {
                                panic!("Accessibility event loop failed: {error}");
                            }
                        }));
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

async fn sync_bus_after_status_change(
    atspi_bus: &mut Option<Bus>,
    change: Option<PropertyChanged<'_, bool>>,
    session_bus: &Connection,
    executor: &Executor<'_>,
) -> zbus::Result<()> {
    let enabled = match change {
        Some(change) => change.get().await?,
        None => false,
    };
    if enabled {
        if atspi_bus.is_none() {
            *atspi_bus = map_or_ignoring_recoverable_error(
                Bus::new(session_bus, executor).await,
                None,
                Some,
            )?;
        }
    } else {
        *atspi_bus = None;
    }
    Ok(())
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

enum LoopEvent<'a> {
    Status(Option<PropertyChanged<'a, bool>>),
    Message(Option<Message>),
}

async fn run_event_loop(
    executor: &Executor<'_>,
    session_bus: Connection,
    rx: Receiver<Message>,
) -> zbus::Result<()> {
    let session_bus_copy = session_bus.clone();
    let _session_bus_task = executor.spawn(async move {
        loop {
            session_bus_copy.executor().tick().await;
        }
    });

    let status = zbus::proxy::Builder::<Proxy<'static>>::new(&session_bus)
        .destination(A11Y_BUS_DEST)?
        .path(A11Y_BUS_PATH)?
        .interface(A11Y_STATUS_IFACE)?
        .build()
        .await?;
    let mut changes = pin!(status.receive_property_changed::<bool>(IS_ENABLED_PROP).await);
    let mut messages = pin!(rx);
    let mut status_open = true;

    let mut atspi_bus: Option<Bus> = None;
    let mut adapters: Vec<AdapterEntry> = Vec::new();

    loop {
        let next = if status_open {
            future::or(
                async { LoopEvent::Status(changes.next().await) },
                async { LoopEvent::Message(messages.next().await) },
            )
            .await
        } else {
            LoopEvent::Message(messages.next().await)
        };
        match next {
            LoopEvent::Status(change) => {
                if change.is_none() {
                    status_open = false;
                }
                sync_bus_after_status_change(&mut atspi_bus, change, &session_bus, executor).await?;
                sync_adapters(&mut adapters, &atspi_bus);
            }
            LoopEvent::Message(Some(message)) => {
                process_adapter_message(&atspi_bus, &mut adapters, message).await?;
            }
            LoopEvent::Message(None) => break,
        }
    }
    Ok(())
}

async fn process_adapter_message(
    atspi_bus: &Option<Bus>,
    adapters: &mut Vec<AdapterEntry>,
    message: Message,
) -> zbus::Result<()> {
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
                bus.register_interfaces(node, interfaces).await?;
            }
        }
        Message::UnregisterInterfaces {
            adapter_id,
            node_id,
            interfaces,
        } => {
            if let Some(bus) = atspi_bus {
                bus.unregister_interfaces(adapter_id, node_id, interfaces)
                    .await?;
            }
        }
        Message::EmitEvent {
            adapter_id,
            event: Event::Object { target, event },
        } => {
            if let Some(bus) = atspi_bus {
                bus.emit_object_event(adapter_id, target, event).await?;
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
                bus.emit_window_event(adapter_id, target, name, event)
                    .await?;
            }
        }
        Message::EmitEvent {
            adapter_id,
            event: Event::Document { target, event },
        } => {
            if let Some(bus) = atspi_bus {
                bus.emit_document_event(adapter_id, target, event).await?;
            }
        }
        Message::EmitEvent {
            event: Event::Cache(_),
            ..
        } => unreachable!("cache events are sent as EmitCacheAdd/EmitCacheRemove"),
        Message::EmitCacheAdd { node } => {
            if let Some(bus) = atspi_bus {
                bus.emit_cache_add(node).await?;
            }
        }
        Message::EmitCacheRemove {
            adapter_id,
            node_id,
        } => {
            if let Some(bus) = atspi_bus {
                bus.emit_cache_remove(adapter_id, node_id).await?;
            }
        }
    }
    Ok(())
}