//! Shared ref-counted `"rune-appmenu"` D-Bus session worker serving `com.canonical.dbusmenu` v3
//! objects at `/MenuBar/<window_menu_id>`, tracking `com.canonical.AppMenu.Registrar` ownership,
//! and registering/unregistering X11 windows with the registrar.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::JoinHandle;
use std::time::Duration;

use async_channel::{Sender, unbounded};
use futures_lite::{FutureExt, StreamExt};
use rustc_hash::FxHashMap;
use zbus::object_server::SignalEmitter;
use zbus::zvariant::{ObjectPath, OwnedValue, Str, Value};
use zbus::{Connection, Proxy};

use super::dbusmenu::{
    DbusMenu, DbusMenuValue, PropUpdates, WindowMenuModel, dispatch_event, dispatch_event_group,
};
use super::{
    MAX_SUBMENU_DEPTH, REGISTRAR_BUS_NAME, classify_registrar_owner_change,
};
use crate::platform::portal;

const REGISTRAR_PATH: &str = "/com/canonical/AppMenu/Registrar";
const REGISTRAR_INTERFACE: &str = "com.canonical.AppMenu.Registrar";
const RPC_TIMEOUT: Duration = Duration::from_secs(5);
const UNREGISTER_TIMEOUT: Duration = Duration::from_millis(500);

/// One dbusmenu node `(ia{sv}av)`; children are variants holding the same shape.
type Layout = (i32, HashMap<String, OwnedValue>, Vec<OwnedValue>);
type RegistrarCallback = Arc<dyn Fn(bool) + Send + Sync>;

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
        on_registrar_change: RegistrarCallback,
        done: mpsc::SyncSender<Result<(), String>>,
    },
    Unregister {
        id: u64,
        path: String,
    },
    LayoutUpdated {
        path: String,
        revision: u32,
        parent: i32,
    },
    PropertiesUpdated {
        path: String,
        props: PropUpdates,
    },
}

struct RegisteredWindow {
    path: String,
    x11_window_id: Option<u32>,
    on_registrar_change: RegistrarCallback,
}

struct SharedBus {
    bus_id: u64,
    refs: usize,
    bus_name: String,
    registrar_owned: Arc<AtomicBool>,
    commands: Sender<BusCommand>,
    worker: Option<JoinHandle<()>>,
}

static BUS: Mutex<Option<SharedBus>> = Mutex::new(None);
static NEXT_BUS_ID: AtomicU64 = AtomicU64::new(1);
static NEXT_MENU_ID: AtomicU64 = AtomicU64::new(1);

async fn registrar_register_window(conn: &Connection, xwindow: u32, path: &str) {
    let Ok(obj_path) = ObjectPath::try_from(path) else {
        return;
    };
    let call = conn.call_method(
        Some(REGISTRAR_BUS_NAME),
        REGISTRAR_PATH,
        Some(REGISTRAR_INTERFACE),
        "RegisterWindow",
        &(xwindow, obj_path),
    );
    drop(portal::timeout(RPC_TIMEOUT, call).await);
}

async fn registrar_unregister_window(conn: &Connection, xwindow: u32) {
    let call = conn.call_method(
        Some(REGISTRAR_BUS_NAME),
        REGISTRAR_PATH,
        Some(REGISTRAR_INTERFACE),
        "UnregisterWindow",
        &(xwindow,),
    );
    drop(portal::timeout(UNREGISTER_TIMEOUT, call).await);
}

fn spawn_worker(
    registrar_owned: Arc<AtomicBool>,
) -> Result<(String, Sender<BusCommand>, JoinHandle<()>), String> {
    let (commands, receiver) = unbounded::<BusCommand>();
    let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<String, String>>(1);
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
                    let has_owner: bool = dbus
                        .call("NameHasOwner", &(REGISTRAR_BUS_NAME,))
                        .await
                        .unwrap_or(false);
                    Ok::<_, zbus::Error>((conn, unique_name, owners, has_owner))
                };
                let (conn, mut owners) = match portal::timeout(RPC_TIMEOUT, setup).await {
                    Some(Ok((conn, unique_name, owners, has_owner))) => {
                        registrar_owned.store(has_owner, Ordering::Release);
                        ready_tx.send(Ok(unique_name)).ok();
                        (conn, owners)
                    }
                    Some(Err(e)) => {
                        ready_tx.send(Err(e.to_string())).ok();
                        return;
                    }
                    None => {
                        ready_tx.send(Err("session bus timed out".into())).ok();
                        return;
                    }
                };

                let mut windows: FxHashMap<u64, RegisteredWindow> = FxHashMap::default();
                enum Wake {
                    Command(Option<BusCommand>),
                    Owner(Option<zbus::Message>),
                }
                loop {
                    let next = async { Wake::Command(receiver.recv().await.ok()) }
                        .or(async { Wake::Owner(owners.next().await) })
                        .await;
                    match next {
                        Wake::Command(Some(BusCommand::Register {
                            id,
                            path,
                            model,
                            x11_window_id,
                            on_registrar_change,
                            done,
                        })) => {
                            let res = conn
                                .object_server()
                                .at(path.as_str(), MenuIface { model })
                                .await
                                .map(|_| ())
                                .map_err(|e| e.to_string());
                            let ok = res.is_ok();
                            if ok {
                                windows.insert(
                                    id,
                                    RegisteredWindow {
                                        path: path.clone(),
                                        x11_window_id,
                                        on_registrar_change,
                                    },
                                );
                            }
                            done.send(res).ok();
                            if ok
                                && registrar_owned.load(Ordering::Acquire)
                                && let Some(xwindow) = x11_window_id
                            {
                                registrar_register_window(&conn, xwindow, &path).await;
                            }
                        }
                        Wake::Command(Some(BusCommand::Unregister { id, path })) => {
                            let removed = windows.remove(&id);
                            conn.object_server().remove::<MenuIface, _>(path.as_str()).await.ok();
                            if registrar_owned.load(Ordering::Acquire)
                                && let Some(xwindow) = removed.and_then(|w| w.x11_window_id)
                            {
                                registrar_unregister_window(&conn, xwindow).await;
                            }
                        }
                        Wake::Command(Some(BusCommand::LayoutUpdated {
                            path,
                            revision,
                            parent,
                        })) => {
                            if let Ok(emitter) = SignalEmitter::new(&conn, path.as_str()) {
                                MenuIface::layout_updated(&emitter, revision, parent).await.ok();
                            }
                        }
                        Wake::Command(Some(BusCommand::PropertiesUpdated { path, props })) => {
                            if let Ok(emitter) = SignalEmitter::new(&conn, path.as_str()) {
                                let updated_props: Vec<(i32, HashMap<String, OwnedValue>)> = props
                                    .updated
                                    .into_iter()
                                    .map(|(id, p)| (id, convert_properties(p)))
                                    .collect();
                                let removed_props: Vec<(i32, Vec<String>)> = props
                                    .removed
                                    .into_iter()
                                    .map(|(id, keys)| {
                                        (id, keys.into_iter().map(str::to_owned).collect())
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
                        Wake::Command(None) | Wake::Owner(None) => break,
                        Wake::Owner(Some(changed)) => {
                            if let Ok((name, _, new_owner)) =
                                changed.body().deserialize::<(String, String, String)>()
                                && let Some(owned) =
                                    classify_registrar_owner_change(&name, &new_owner)
                            {
                                let prev = registrar_owned.swap(owned, Ordering::AcqRel);
                                if owned {
                                    for entry in windows.values() {
                                        if let Some(xwindow) = entry.x11_window_id {
                                            registrar_register_window(&conn, xwindow, &entry.path)
                                                .await;
                                        }
                                    }
                                }
                                if prev != owned {
                                    for entry in windows.values() {
                                        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(
                                            || (entry.on_registrar_change)(owned),
                                        ))
                                        .is_err()
                                        {
                                            eprintln!(
                                                "rune: native menu registrar callback panicked"
                                            );
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                conn.close().await.ok();
            });
        })
        .map_err(|e| e.to_string())?;

    match ready_rx.recv() {
        Ok(Ok(bus_name)) => Ok((bus_name, commands, worker)),
        Ok(Err(e)) => {
            worker.join().ok();
            Err(e)
        }
        Err(_) => {
            worker.join().ok();
            Err("appmenu bus thread exited".into())
        }
    }
}

fn acquire_bus() -> Result<(u64, String, Arc<AtomicBool>, Sender<BusCommand>), String> {
    let mut slot = crate::sync::lock_unpoisoned(&BUS);
    if let Some(bus) = slot.as_mut() {
        bus.refs += 1;
        return Ok((
            bus.bus_id,
            bus.bus_name.clone(),
            bus.registrar_owned.clone(),
            bus.commands.clone(),
        ));
    }
    let registrar_owned = Arc::new(AtomicBool::new(false));
    let (bus_name, commands, worker) = spawn_worker(registrar_owned.clone())?;
    let bus_id = NEXT_BUS_ID.fetch_add(1, Ordering::Relaxed);
    *slot = Some(SharedBus {
        bus_id,
        refs: 1,
        bus_name: bus_name.clone(),
        registrar_owned: registrar_owned.clone(),
        commands: commands.clone(),
        worker: Some(worker),
    });
    Ok((bus_id, bus_name, registrar_owned, commands))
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
        if let Some(worker) = bus.worker.take() {
            worker.join().ok();
        }
    }
}

/// Immediately closes the shared `"rune-appmenu"` D-Bus worker channel on process exit (matching
/// `tray::remove_all`).
pub(super) fn shutdown() {
    let taken = crate::sync::lock_unpoisoned(&BUS).take();
    if let Some(bus) = taken {
        bus.commands.close();
    }
}

/// One window's active `com.canonical.dbusmenu` registration on the shared `"rune-appmenu"`
/// session worker. Dropping unregisters `/MenuBar/<id>`, calls `UnregisterWindow` on X11, and
/// cleanly shuts down the worker thread when the last registration drops.
pub(super) struct BusRegistration {
    bus_id: u64,
    id: u64,
    bus_name: String,
    object_path: String,
    registrar_owned: Arc<AtomicBool>,
    commands: Sender<BusCommand>,
}

impl BusRegistration {
    pub(super) fn new(
        model: Arc<Mutex<WindowMenuModel>>,
        x11_window_id: Option<u32>,
        on_registrar_change: RegistrarCallback,
    ) -> Result<Self, String> {
        let (bus_id, bus_name, registrar_owned, commands) = acquire_bus()?;
        let id = NEXT_MENU_ID.fetch_add(1, Ordering::Relaxed);
        let object_path = format!("/MenuBar/{id}");
        let (done_tx, done_rx) = mpsc::sync_channel(1);
        let sent = commands.try_send(BusCommand::Register {
            id,
            path: object_path.clone(),
            model,
            x11_window_id,
            on_registrar_change,
            done: done_tx,
        });
        if sent.is_err() {
            release_bus(bus_id);
            return Err("appmenu bus worker stopped".into());
        }
        match done_rx.recv_timeout(RPC_TIMEOUT) {
            Ok(Ok(())) => Ok(Self {
                bus_id,
                id,
                bus_name,
                object_path,
                registrar_owned,
                commands,
            }),
            Ok(Err(e)) => {
                release_bus(bus_id);
                Err(e)
            }
            Err(_) => {
                release_bus(bus_id);
                Err("appmenu object registration timed out".into())
            }
        }
    }

    pub(super) fn bus_name(&self) -> &str {
        &self.bus_name
    }

    pub(super) fn object_path(&self) -> &str {
        &self.object_path
    }

    pub(super) fn registrar_owned(&self) -> bool {
        self.registrar_owned.load(Ordering::Acquire)
    }

    pub(super) fn emit_layout_updated(&self, revision: u32, parent: i32) {
        self.commands
            .try_send(BusCommand::LayoutUpdated {
                path: self.object_path.clone(),
                revision,
                parent,
            })
            .ok();
    }

    pub(super) fn emit_properties_updated(&self, props: PropUpdates) {
        self.commands
            .try_send(BusCommand::PropertiesUpdated {
                path: self.object_path.clone(),
                props,
            })
            .ok();
    }
}

impl Drop for BusRegistration {
    fn drop(&mut self) {
        self.commands
            .try_send(BusCommand::Unregister {
                id: self.id,
                path: self.object_path.clone(),
            })
            .ok();
        release_bus(self.bus_id);
    }
}