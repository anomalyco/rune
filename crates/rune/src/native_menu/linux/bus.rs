//! Shared ref-counted `"rune-appmenu"` D-Bus session worker serving `com.canonical.dbusmenu` v3
//! objects at `/MenuBar/<window_menu_id>`, tracking `com.canonical.AppMenu.Registrar` ownership,
//! and registering/unregistering X11 windows with the registrar.
//!
//! All D-Bus connection setup, object registration, and teardown run asynchronously on the worker
//! thread so the UI thread never blocks on session D-Bus I/O. Window state changes (served,
//! registrar ownership, and bus disconnect) update lock-free atomics in [`WindowBusStatus`] and
//! wake the window via its [`Waker`].

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::JoinHandle;
use std::time::Duration;

use async_channel::{Receiver, Sender, bounded, unbounded};
use futures_lite::{FutureExt, StreamExt};
use rune_core::fx::FxHashMap;
use zbus::object_server::SignalEmitter;
use zbus::zvariant::{ObjectPath, OwnedValue, Str, Value};
use zbus::{Connection, Proxy};

use super::dbusmenu::{
    DbusMenu, DbusMenuValue, PropUpdates, WindowMenuModel, dispatch_event, dispatch_event_group,
};
use super::{
    MAX_SUBMENU_DEPTH, REGISTRAR_BUS_NAME, WindowBusStatus, classify_registrar_owner_change,
};
use crate::platform::portal;
use crate::runtime::Waker;

const REGISTRAR_PATH: &str = "/com/canonical/AppMenu/Registrar";
const REGISTRAR_INTERFACE: &str = "com.canonical.AppMenu.Registrar";
const RPC_TIMEOUT: Duration = Duration::from_secs(5);
const UNREGISTER_TIMEOUT: Duration = Duration::from_millis(500);
const CLOSE_TIMEOUT: Duration = Duration::from_millis(250);
const SHUTDOWN_JOIN_TIMEOUT: Duration = Duration::from_millis(50);

/// One dbusmenu node `(ia{sv}av)`; children are variants holding the same shape.
type Layout = (i32, HashMap<String, OwnedValue>, Vec<OwnedValue>);

fn convert_value(v: DbusMenuValue) -> Option<OwnedValue> {
    match v {
        DbusMenuValue::StaticStr(s) => Some(OwnedValue::from(Str::from_static(s))),
        DbusMenuValue::Str(s) => Some(OwnedValue::from(Str::from(s))),
        DbusMenuValue::Bool(b) => Some(OwnedValue::from(b)),
        DbusMenuValue::Int(i) => Some(OwnedValue::from(i)),
        DbusMenuValue::Shortcut(s) => OwnedValue::try_from(Value::from(s)).ok(),
    }
}

fn convert_properties(props: Vec<(&'static str, DbusMenuValue)>) -> HashMap<String, OwnedValue> {
    props
        .into_iter()
        .filter_map(|(k, v)| Some((k.to_owned(), convert_value(v)?)))
        .collect()
}

fn layout_node(
    menu: &DbusMenu,
    id: i32,
    recursion_depth: i32,
    remaining_levels: usize,
    property_names: &[String],
    visited: &mut HashSet<i32>,
) -> Layout {
    let children = if recursion_depth != 0 && remaining_levels > 0 && visited.insert(id) {
        let next_depth = if recursion_depth < 0 { -1 } else { recursion_depth - 1 };
        let out = menu
            .children_of(id)
            .iter()
            .filter_map(|&child| {
                let node = layout_node(
                    menu,
                    child,
                    next_depth,
                    remaining_levels - 1,
                    property_names,
                    visited,
                );
                OwnedValue::try_from(Value::from(node)).ok()
            })
            .collect();
        visited.remove(&id);
        out
    } else {
        Vec::new()
    };
    (id, convert_properties(menu.properties(id, property_names)), children)
}

fn layout_with_depth(
    menu: &DbusMenu,
    id: i32,
    recursion_depth: i32,
    property_names: &[String],
) -> Layout {
    let mut visited = HashSet::new();
    // Root (0) + top-level menus (1) + MAX_SUBMENU_DEPTH nested levels.
    layout_node(menu, id, recursion_depth, MAX_SUBMENU_DEPTH + 2, property_names, &mut visited)
}

struct MenuIface {
    model: Arc<Mutex<WindowMenuModel>>,
}

#[zbus::interface(name = "com.canonical.dbusmenu")]
impl MenuIface {
    fn get_layout(
        &self,
        parent_id: i32,
        recursion_depth: i32,
        property_names: Vec<String>,
    ) -> (u32, Layout) {
        let model = crate::sync::lock_unpoisoned(&self.model);
        (
            model.menu().revision(),
            layout_with_depth(model.menu(), parent_id, recursion_depth, &property_names),
        )
    }

    fn get_group_properties(
        &self,
        ids: Vec<i32>,
        property_names: Vec<String>,
    ) -> Vec<(i32, HashMap<String, OwnedValue>)> {
        let model = crate::sync::lock_unpoisoned(&self.model);
        let menu = model.menu();
        let ids: Vec<i32> = if ids.is_empty() { menu.ids().collect() } else { ids };
        ids.into_iter()
            .filter(|&id| menu.contains_id(id))
            .map(|id| (id, convert_properties(menu.properties(id, &property_names))))
            .collect()
    }

    fn get_property(&self, id: i32, name: String) -> zbus::fdo::Result<OwnedValue> {
        let model = crate::sync::lock_unpoisoned(&self.model);
        let filter = [name];
        convert_properties(model.menu().properties(id, &filter))
            .remove(&filter[0])
            .ok_or_else(|| zbus::fdo::Error::InvalidArgs("no such menu property".into()))
    }

    fn event(&self, id: i32, event_id: String, _data: OwnedValue, _timestamp: u32) {
        dispatch_event(&self.model, id, &event_id);
    }

    fn event_group(&self, events: Vec<(i32, String, OwnedValue, u32)>) -> Vec<i32> {
        let pairs: Vec<(i32, &str)> =
            events.iter().map(|(id, ev, _, _)| (*id, ev.as_str())).collect();
        dispatch_event_group(&self.model, &pairs)
    }

    fn about_to_show(&self, id: i32) -> bool {
        crate::sync::lock_unpoisoned(&self.model).about_to_show(id)
    }

    fn about_to_show_group(&self, ids: Vec<i32>) -> (Vec<i32>, Vec<i32>) {
        crate::sync::lock_unpoisoned(&self.model).about_to_show_group(&ids)
    }

    #[zbus(property)]
    fn version(&self) -> u32 {
        3
    }

    #[zbus(property)]
    fn text_direction(&self) -> &str {
        "ltr"
    }

    #[zbus(property)]
    fn status(&self) -> &str {
        "normal"
    }

    #[zbus(property)]
    fn icon_theme_path(&self) -> Vec<String> {
        Vec::new()
    }

    #[zbus(signal)]
    async fn layout_updated(
        emitter: &SignalEmitter<'_>,
        revision: u32,
        parent: i32,
    ) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn items_properties_updated(
        emitter: &SignalEmitter<'_>,
        updated_props: Vec<(i32, HashMap<String, OwnedValue>)>,
        removed_props: Vec<(i32, Vec<String>)>,
    ) -> zbus::Result<()>;
}

enum BusCommand {
    Register {
        id: u64,
        path: String,
        model: Arc<Mutex<WindowMenuModel>>,
        x11_window_id: Option<u32>,
        status: Arc<WindowBusStatus>,
        wake: Waker,
    },
    Unregister {
        id: u64,
        path: String,
    },
    LayoutUpdated {
        id: u64,
        revision: u32,
        parent: i32,
    },
    PropertiesUpdated {
        id: u64,
        props: PropUpdates,
    },
}

struct RegisteredWindow {
    path: String,
    x11_window_id: Option<u32>,
    status: Arc<WindowBusStatus>,
    wake: Waker,
}

struct SharedBus {
    bus_id: u64,
    refs: usize,
    bus_name: Arc<Mutex<Option<String>>>,
    exited: Arc<AtomicBool>,
    commands: Sender<BusCommand>,
    cancel: Sender<()>,
    done: Option<mpsc::Receiver<()>>,
    worker: Option<JoinHandle<()>>,
}

struct AcquiredBus {
    bus_id: u64,
    bus_name: Arc<Mutex<Option<String>>>,
    commands: Sender<BusCommand>,
}

static BUS: Mutex<Option<SharedBus>> = Mutex::new(None);
static NEXT_BUS_ID: AtomicU64 = AtomicU64::new(1);
static NEXT_MENU_ID: AtomicU64 = AtomicU64::new(1);

fn wake_safely(wake: &Waker) {
    if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| wake())).is_err() {
        eprintln!("rune: native menu wake callback panicked");
    }
}

async fn or_cancel<T>(
    cancel: &Receiver<()>,
    limit: Duration,
    future: impl Future<Output = T>,
) -> Option<T> {
    async {
        cancel.recv().await.ok();
        None
    }
    .or(portal::timeout(limit, future))
    .await
}

async fn registrar_register_window(
    conn: &Connection,
    cancel: &Receiver<()>,
    xwindow: u32,
    path: &str,
) {
    let Ok(obj_path) = ObjectPath::try_from(path) else {
        return;
    };
    let args = (xwindow, obj_path);
    let call = conn.call_method(
        Some(REGISTRAR_BUS_NAME),
        REGISTRAR_PATH,
        Some(REGISTRAR_INTERFACE),
        "RegisterWindow",
        &args,
    );
    drop(or_cancel(cancel, RPC_TIMEOUT, call).await);
}

async fn registrar_unregister_window(conn: &Connection, cancel: &Receiver<()>, xwindow: u32) {
    let args = (xwindow,);
    let call = conn.call_method(
        Some(REGISTRAR_BUS_NAME),
        REGISTRAR_PATH,
        Some(REGISTRAR_INTERFACE),
        "UnregisterWindow",
        &args,
    );
    drop(or_cancel(cancel, UNREGISTER_TIMEOUT, call).await);
}

fn fail_pending_registrations(receiver: &Receiver<BusCommand>) {
    while let Ok(cmd) = receiver.try_recv() {
        if let BusCommand::Register { status, wake, .. } = cmd {
            status.mark_disconnected();
            wake_safely(&wake);
        }
    }
}

fn spawn_worker(
    bus_name: Arc<Mutex<Option<String>>>,
    exited: Arc<AtomicBool>,
) -> Result<(Sender<BusCommand>, Sender<()>, mpsc::Receiver<()>, JoinHandle<()>), String> {
    let (commands, receiver) = unbounded::<BusCommand>();
    let (cancel, cancel_rx) = bounded::<()>(1);
    let (done_tx, done_rx) = mpsc::sync_channel::<()>(1);
    let worker = std::thread::Builder::new()
        .name("rune-appmenu".into())
        .spawn(move || {
            async_io::block_on(async move {
                let setup = async {
                    let conn = zbus::connection::Builder::session()?.build().await?;
                    let unique_name = conn
                        .unique_name()
                        .ok_or_else(|| {
                            zbus::Error::Failure("session bus connection has no unique name".into())
                        })?
                        .to_string();
                    let dbus = Proxy::new(
                        &conn,
                        "org.freedesktop.DBus",
                        "/org/freedesktop/DBus",
                        "org.freedesktop.DBus",
                    )
                    .await?;
                    // Subscribe before querying `NameHasOwner` so a concurrent registrar start or
                    // stop cannot slip between the probe and the signal stream.
                    let owners = dbus
                        .receive_signal_with_args("NameOwnerChanged", &[(0, REGISTRAR_BUS_NAME)])
                        .await?;
                    let owner_args = (REGISTRAR_BUS_NAME,);
                    let has_owner: bool =
                        dbus.call("NameHasOwner", &owner_args).await.unwrap_or(false);
                    Ok::<_, zbus::Error>((conn, unique_name, owners, has_owner))
                };
                let (conn, mut owners, mut registrar_owned) =
                    match or_cancel(&cancel_rx, RPC_TIMEOUT, setup).await {
                        Some(Ok((conn, unique_name, owners, has_owner))) => {
                            *crate::sync::lock_unpoisoned(&bus_name) = Some(unique_name);
                            (conn, owners, has_owner)
                        }
                        Some(Err(_)) | None => {
                            exited.store(true, Ordering::Release);
                            fail_pending_registrations(&receiver);
                            done_tx.send(()).ok();
                            return;
                        }
                    };

                let mut windows: FxHashMap<u64, RegisteredWindow> = FxHashMap::default();
                enum Wake {
                    Command(Option<BusCommand>),
                    Owner(Option<zbus::Message>),
                    Cancelled,
                }
                loop {
                    let next = async { Wake::Command(receiver.recv().await.ok()) }
                        .or(async { Wake::Owner(owners.next().await) })
                        .or(async {
                            cancel_rx.recv().await.ok();
                            Wake::Cancelled
                        })
                        .await;
                    match next {
                        Wake::Command(Some(BusCommand::Register {
                            id,
                            path,
                            model,
                            x11_window_id,
                            status,
                            wake,
                        })) => {
                            let ok = conn
                                .object_server()
                                .at(path.as_str(), MenuIface { model })
                                .await
                                .is_ok();
                            if ok {
                                status.set_served(true);
                                status.set_registrar_owned(registrar_owned);
                                windows.insert(
                                    id,
                                    RegisteredWindow {
                                        path: path.clone(),
                                        x11_window_id,
                                        status,
                                        wake: wake.clone(),
                                    },
                                );
                                wake_safely(&wake);
                                if registrar_owned && let Some(xwindow) = x11_window_id {
                                    registrar_register_window(&conn, &cancel_rx, xwindow, &path)
                                        .await;
                                }
                            } else {
                                status.mark_disconnected();
                                wake_safely(&wake);
                            }
                        }
                        Wake::Command(Some(BusCommand::Unregister { id, path })) => {
                            let removed = windows.remove(&id);
                            if let Some(entry) = &removed {
                                entry.status.set_served(false);
                                entry.status.set_registrar_owned(false);
                            }
                            conn.object_server().remove::<MenuIface, _>(path.as_str()).await.ok();
                            if registrar_owned
                                && let Some(xwindow) = removed.and_then(|w| w.x11_window_id)
                            {
                                registrar_unregister_window(&conn, &cancel_rx, xwindow).await;
                            }
                        }
                        Wake::Command(Some(BusCommand::LayoutUpdated {
                            id,
                            revision,
                            parent,
                        })) => {
                            if let Some(entry) = windows.get(&id)
                                && let Ok(emitter) = SignalEmitter::new(&conn, entry.path.as_str())
                            {
                                MenuIface::layout_updated(&emitter, revision, parent).await.ok();
                            }
                        }
                        Wake::Command(Some(BusCommand::PropertiesUpdated { id, props })) => {
                            if let Some(entry) = windows.get(&id)
                                && let Ok(emitter) = SignalEmitter::new(&conn, entry.path.as_str())
                            {
                                let updated_props: Vec<(i32, HashMap<String, OwnedValue>)> = props
                                    .updated
                                    .into_iter()
                                    .map(|(item_id, p)| (item_id, convert_properties(p)))
                                    .collect();
                                let removed_props: Vec<(i32, Vec<String>)> = props
                                    .removed
                                    .into_iter()
                                    .map(|(item_id, keys)| {
                                        (item_id, keys.into_iter().map(str::to_owned).collect())
                                    })
                                    .collect();
                                MenuIface::items_properties_updated(
                                    &emitter,
                                    updated_props,
                                    removed_props,
                                )
                                .await
                                .ok();
                            }
                        }
                        Wake::Command(None) | Wake::Owner(None) | Wake::Cancelled => break,
                        Wake::Owner(Some(changed)) => {
                            if let Ok((name, _, new_owner)) =
                                changed.body().deserialize::<(String, String, String)>()
                                && let Some(owned) =
                                    classify_registrar_owner_change(&name, &new_owner)
                            {
                                let prev = registrar_owned;
                                registrar_owned = owned;
                                if owned {
                                    for entry in windows.values() {
                                        if let Some(xwindow) = entry.x11_window_id {
                                            registrar_register_window(
                                                &conn,
                                                &cancel_rx,
                                                xwindow,
                                                &entry.path,
                                            )
                                            .await;
                                        }
                                    }
                                }
                                if prev != owned {
                                    for entry in windows.values() {
                                        entry.status.set_registrar_owned(owned);
                                        wake_safely(&entry.wake);
                                    }
                                }
                            }
                        }
                    }
                }

                // Clear export status and wake every surviving window on disconnect or shutdown
                // so `Cx::has_native_menubar()` immediately falls back to `false`.
                exited.store(true, Ordering::Release);
                for entry in windows.values() {
                    entry.status.mark_disconnected();
                    wake_safely(&entry.wake);
                }
                fail_pending_registrations(&receiver);
                drop(portal::timeout(CLOSE_TIMEOUT, conn.close()).await);
                done_tx.send(()).ok();
            });
        })
        .map_err(|e| e.to_string())?;

    Ok((commands, cancel, done_rx, worker))
}

fn acquire_bus() -> Result<AcquiredBus, String> {
    let mut slot = crate::sync::lock_unpoisoned(&BUS);
    if let Some(bus) = slot.as_mut()
        && !bus.exited.load(Ordering::Acquire)
    {
        bus.refs += 1;
        return Ok(AcquiredBus {
            bus_id: bus.bus_id,
            bus_name: bus.bus_name.clone(),
            commands: bus.commands.clone(),
        });
    }
    // Discard any exited prior worker before spawning a fresh session connection.
    let stale = slot.take();
    if let Some(stale) = stale {
        stale.commands.close();
        stale.cancel.close();
    }
    let bus_name = Arc::new(Mutex::new(None));
    let exited = Arc::new(AtomicBool::new(false));
    let (commands, cancel, done, worker) = spawn_worker(bus_name.clone(), exited.clone())?;
    let bus_id = NEXT_BUS_ID.fetch_add(1, Ordering::Relaxed);
    *slot = Some(SharedBus {
        bus_id,
        refs: 1,
        bus_name: bus_name.clone(),
        exited,
        commands: commands.clone(),
        cancel,
        done: Some(done),
        worker: Some(worker),
    });
    Ok(AcquiredBus { bus_id, bus_name, commands })
}

fn release_bus(bus_id: u64) {
    let finished = {
        let mut slot = crate::sync::lock_unpoisoned(&BUS);
        if slot.as_ref().is_some_and(|b| b.bus_id == bus_id) {
            let bus = slot.as_mut().unwrap();
            bus.refs = bus.refs.saturating_sub(1);
            if bus.refs == 0 { slot.take() } else { None }
        } else {
            None
        }
    };
    if let Some(mut bus) = finished {
        bus.commands.close();
        bus.cancel.close();
        // Join cleanly when the worker exits promptly; detach if the session bus is wedged so
        // UI teardown never stalls indefinitely.
        let exited_promptly = bus
            .done
            .take()
            .is_some_and(|rx| rx.recv_timeout(SHUTDOWN_JOIN_TIMEOUT).is_ok());
        if exited_promptly && let Some(worker) = bus.worker.take() {
            worker.join().ok();
        }
    }
}

/// Immediately signals the shared `"rune-appmenu"` D-Bus worker to close on process exit
/// (matching `tray::remove_all`) without blocking fast exit.
pub(super) fn shutdown() {
    let taken = crate::sync::lock_unpoisoned(&BUS).take();
    if let Some(bus) = taken {
        bus.commands.close();
        bus.cancel.close();
    }
}

/// One window's active `com.canonical.dbusmenu` registration on the shared `"rune-appmenu"`
/// session worker. Registration is non-blocking; the worker updates `status` and fires `wake`
/// once `/MenuBar/<id>` is served or if the session bus disconnects.
pub(super) struct BusRegistration {
    bus_id: u64,
    id: u64,
    bus_name: Arc<Mutex<Option<String>>>,
    object_path: String,
    status: Arc<WindowBusStatus>,
    commands: Sender<BusCommand>,
}

impl BusRegistration {
    pub(super) fn new(
        model: Arc<Mutex<WindowMenuModel>>,
        x11_window_id: Option<u32>,
        wake: Waker,
    ) -> Result<Self, String> {
        let acquired = acquire_bus()?;
        let id = NEXT_MENU_ID.fetch_add(1, Ordering::Relaxed);
        let object_path = format!("/MenuBar/{id}");
        let status = Arc::new(WindowBusStatus::default());
        let sent = acquired.commands.try_send(BusCommand::Register {
            id,
            path: object_path.clone(),
            model,
            x11_window_id,
            status: status.clone(),
            wake,
        });
        if sent.is_err() {
            status.mark_disconnected();
            release_bus(acquired.bus_id);
            return Err("appmenu bus worker stopped".into());
        }
        Ok(Self {
            bus_id: acquired.bus_id,
            id,
            bus_name: acquired.bus_name,
            object_path,
            status,
            commands: acquired.commands,
        })
    }

    pub(super) fn bus_name(&self) -> Option<String> {
        crate::sync::lock_unpoisoned(&self.bus_name).clone()
    }

    pub(super) fn object_path(&self) -> &str {
        &self.object_path
    }

    pub(super) fn is_served(&self) -> bool {
        self.status.is_served()
    }

    pub(super) fn is_registrar_owned(&self) -> bool {
        self.status.is_registrar_owned()
    }

    pub(super) fn is_disconnected(&self) -> bool {
        self.status.is_disconnected()
    }

    pub(super) fn emit_layout_updated(&self, revision: u32, parent: i32) {
        if !self.is_served() {
            return;
        }
        self.commands
            .try_send(BusCommand::LayoutUpdated { id: self.id, revision, parent })
            .ok();
    }

    pub(super) fn emit_properties_updated(&self, props: PropUpdates) {
        if !self.is_served() {
            return;
        }
        self.commands
            .try_send(BusCommand::PropertiesUpdated { id: self.id, props })
            .ok();
    }
}

impl Drop for BusRegistration {
    fn drop(&mut self) {
        self.status.set_served(false);
        self.status.set_registrar_owned(false);
        self.commands
            .try_send(BusCommand::Unregister { id: self.id, path: self.object_path.clone() })
            .ok();
        release_bus(self.bus_id);
    }
}