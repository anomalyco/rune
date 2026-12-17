//! Shared ref-counted `"rune-appmenu"` D-Bus session worker serving `com.canonical.dbusmenu` v3
//! objects at `/MenuBar/<window_menu_id>`, tracking `com.canonical.AppMenu.Registrar` ownership,
//! and registering/unregistering X11 windows with the registrar.
//!
//! All D-Bus connection setup, object registration, and teardown run on the dedicated synchronous
//! worker thread so the UI thread never blocks on session D-Bus I/O. Window state changes (served,
//! registrar ownership, and bus disconnect) update lock-free atomics in [`WindowBusStatus`] and
//! wake the window via its [`Waker`].

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::JoinHandle;
use std::time::Duration;

use rune_core::fx::FxHashMap;
use rune_dbus::{
    CallContext, Connection, DbusDecode, Decoder, EncodedBody, Interface, MatchRule, MethodError,
    ObjectPath, PollSource, Signature, SubscriptionId, TryRecv, Value, VarDict, WakeReceiver,
    WakeSender, Wakeup, dbus_properties, poll_until, wake_channel,
};

use super::dbusmenu::{
    DbusMenu, DbusMenuValue, PropUpdates, WindowMenuModel, dispatch_event, dispatch_event_group,
};
use super::{
    MAX_SUBMENU_DEPTH, REGISTRAR_BUS_NAME, WindowBusStatus, classify_registrar_owner_change,
};
use crate::runtime::Waker;

const DBUSMENU_INTERFACE: &str = "com.canonical.dbusmenu";
const DBUS_NAME: &str = "org.freedesktop.DBus";
const DBUS_PATH: &str = "/org/freedesktop/DBus";
const REGISTRAR_PATH: &str = "/com/canonical/AppMenu/Registrar";
const REGISTRAR_INTERFACE: &str = "com.canonical.AppMenu.Registrar";
const RPC_TIMEOUT: Duration = Duration::from_secs(5);
const UNREGISTER_TIMEOUT: Duration = Duration::from_millis(500);
const SHUTDOWN_JOIN_TIMEOUT: Duration = Duration::from_millis(50);

/// One dbusmenu node `(ia{sv}av)`; children are variants holding the same shape.
type Layout = (i32, VarDict, Vec<Value>);

fn convert_value(v: DbusMenuValue) -> Value {
    match v {
        DbusMenuValue::StaticStr(s) => Value::from(s),
        DbusMenuValue::Str(s) => Value::from(s),
        DbusMenuValue::Bool(b) => Value::from(b),
        DbusMenuValue::Int(i) => Value::from(i),
        DbusMenuValue::Shortcut(s) => Value::Array(
            Signature::from_static("as"),
            s.into_iter().map(Value::from).collect(),
        ),
    }
}

fn convert_properties(props: Vec<(&'static str, DbusMenuValue)>) -> VarDict {
    props
        .into_iter()
        .map(|(k, v)| (k.to_owned(), convert_value(v)))
        .collect()
}

fn layout_to_value((id, props, children): Layout) -> Value {
    Value::Struct(vec![
        Value::I32(id),
        Value::from(props),
        Value::Array(Signature::from_static("v"), children),
    ])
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
            .map(|&child| {
                let node = layout_node(
                    menu,
                    child,
                    next_depth,
                    remaining_levels - 1,
                    property_names,
                    visited,
                );
                layout_to_value(node)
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

impl Interface for MenuIface {
    fn name(&self) -> &'static str {
        DBUSMENU_INTERFACE
    }

    dbus_properties!(
        self,
        get: {
            "Version": "u" => Ok::<_, MethodError>(3u32),
            "TextDirection": "s" => Ok::<_, MethodError>("ltr"),
            "Status": "s" => Ok::<_, MethodError>("normal"),
            "IconThemePath": "as" => Ok::<_, MethodError>(Vec::<String>::new()),
        }
    );

    fn introspect_methods(&self, out: &mut String) {
        out.push_str(
            "    <method name=\"GetLayout\"><arg name=\"parentId\" type=\"i\" direction=\"in\"/><arg name=\"recursionDepth\" type=\"i\" direction=\"in\"/><arg name=\"propertyNames\" type=\"as\" direction=\"in\"/><arg name=\"revision\" type=\"u\" direction=\"out\"/><arg name=\"layout\" type=\"(ia{sv}av)\" direction=\"out\"/></method>\n\
             \x20   <method name=\"GetGroupProperties\"><arg name=\"ids\" type=\"ai\" direction=\"in\"/><arg name=\"propertyNames\" type=\"as\" direction=\"in\"/><arg name=\"properties\" type=\"a(ia{sv})\" direction=\"out\"/></method>\n\
             \x20   <method name=\"GetProperty\"><arg name=\"id\" type=\"i\" direction=\"in\"/><arg name=\"name\" type=\"s\" direction=\"in\"/><arg name=\"value\" type=\"v\" direction=\"out\"/></method>\n\
             \x20   <method name=\"Event\"><arg name=\"id\" type=\"i\" direction=\"in\"/><arg name=\"eventId\" type=\"s\" direction=\"in\"/><arg name=\"data\" type=\"v\" direction=\"in\"/><arg name=\"timestamp\" type=\"u\" direction=\"in\"/></method>\n\
             \x20   <method name=\"EventGroup\"><arg name=\"events\" type=\"a(isvu)\" direction=\"in\"/><arg name=\"idErrors\" type=\"ai\" direction=\"out\"/></method>\n\
             \x20   <method name=\"AboutToShow\"><arg name=\"id\" type=\"i\" direction=\"in\"/><arg name=\"needUpdate\" type=\"b\" direction=\"out\"/></method>\n\
             \x20   <method name=\"AboutToShowGroup\"><arg name=\"ids\" type=\"ai\" direction=\"in\"/><arg name=\"updatesNeeded\" type=\"ai\" direction=\"out\"/><arg name=\"idErrors\" type=\"ai\" direction=\"out\"/></method>\n\
             \x20   <signal name=\"LayoutUpdated\"><arg name=\"revision\" type=\"u\"/><arg name=\"parent\" type=\"i\"/></signal>\n\
             \x20   <signal name=\"ItemsPropertiesUpdated\"><arg name=\"updatedProps\" type=\"a(ia{sv})\"/><arg name=\"removedProps\" type=\"a(ias)\"/></signal>\n",
        );
    }

    fn expected_method_signature(&self, member: &str) -> Option<&'static str> {
        match member {
            "GetLayout" => Some("iias"),
            "GetGroupProperties" => Some("aias"),
            "GetProperty" => Some("is"),
            "Event" => Some("isvu"),
            "EventGroup" => Some("a(isvu)"),
            "AboutToShow" => Some("i"),
            "AboutToShowGroup" => Some("ai"),
            _ => None,
        }
    }

    fn call(
        &self,
        _ctx: &CallContext<'_>,
        member: &str,
        args: &mut Decoder<'_>,
    ) -> Result<EncodedBody, MethodError> {
        match member {
            "GetLayout" => {
                let parent_id = i32::decode(args)?;
                let recursion_depth = i32::decode(args)?;
                let property_names = Vec::<String>::decode(args)?;
                let model = crate::sync::lock_unpoisoned(&self.model);
                let rev = model.menu().revision();
                let layout = layout_with_depth(model.menu(), parent_id, recursion_depth, &property_names);
                Ok(EncodedBody::encode(&(rev, layout))?)
            }
            "GetGroupProperties" => {
                let ids = Vec::<i32>::decode(args)?;
                let property_names = Vec::<String>::decode(args)?;
                let model = crate::sync::lock_unpoisoned(&self.model);
                let menu = model.menu();
                let ids: Vec<i32> = if ids.is_empty() { menu.ids().collect() } else { ids };
                let out: Vec<(i32, VarDict)> = ids
                    .into_iter()
                    .filter(|&id| menu.contains_id(id))
                    .map(|id| (id, convert_properties(menu.properties(id, &property_names))))
                    .collect();
                Ok(EncodedBody::encode(&(out,))?)
            }
            "GetProperty" => {
                let id = i32::decode(args)?;
                let name = String::decode(args)?;
                let model = crate::sync::lock_unpoisoned(&self.model);
                let filter = [name];
                let val = convert_properties(model.menu().properties(id, &filter))
                    .remove(&filter[0])
                    .ok_or_else(|| MethodError::invalid_args("no such menu property"))?;
                Ok(EncodedBody::encode(&(val,))?)
            }
            "Event" => {
                let id = i32::decode(args)?;
                let event_id = String::decode(args)?;
                let _data = Value::decode(args)?;
                let _timestamp = u32::decode(args)?;
                dispatch_event(&self.model, id, &event_id);
                Ok(EncodedBody::empty())
            }
            "EventGroup" => {
                let events = Vec::<(i32, String, Value, u32)>::decode(args)?;
                let pairs: Vec<(i32, &str)> =
                    events.iter().map(|(id, ev, _, _)| (*id, ev.as_str())).collect();
                let missing = dispatch_event_group(&self.model, &pairs);
                Ok(EncodedBody::encode(&(missing,))?)
            }
            "AboutToShow" => {
                let id = i32::decode(args)?;
                let changed = crate::sync::lock_unpoisoned(&self.model).about_to_show(id);
                Ok(EncodedBody::encode(&(changed,))?)
            }
            "AboutToShowGroup" => {
                let ids = Vec::<i32>::decode(args)?;
                let (updates, errors) =
                    crate::sync::lock_unpoisoned(&self.model).about_to_show_group(&ids);
                Ok(EncodedBody::encode(&(updates, errors))?)
            }
            _ => Err(MethodError::unknown_method(member)),
        }
    }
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

struct CancelSignal {
    cancelled: AtomicBool,
    wakeup: Wakeup,
}

impl CancelSignal {
    fn new() -> std::io::Result<Self> {
        Ok(Self { cancelled: AtomicBool::new(false), wakeup: Wakeup::new()? })
    }

    fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
        self.wakeup.wake();
    }

    fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }
}

struct SharedBus {
    bus_id: u64,
    refs: usize,
    bus_name: Arc<Mutex<Option<String>>>,
    exited: Arc<AtomicBool>,
    commands: WakeSender<BusCommand>,
    cancel: Arc<CancelSignal>,
    done: Option<mpsc::Receiver<()>>,
    worker: Option<JoinHandle<()>>,
}

struct AcquiredBus {
    bus_id: u64,
    bus_name: Arc<Mutex<Option<String>>>,
    commands: WakeSender<BusCommand>,
}

static BUS: Mutex<Option<SharedBus>> = Mutex::new(None);
static NEXT_BUS_ID: AtomicU64 = AtomicU64::new(1);
static NEXT_MENU_ID: AtomicU64 = AtomicU64::new(1);

fn wake_safely(wake: &Waker) {
    if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| wake())).is_err() {
        eprintln!("rune: native menu wake callback panicked");
    }
}

fn registrar_register_window(
    conn: &Connection,
    cancel: &CancelSignal,
    xwindow: u32,
    path: &str,
) {
    if cancel.is_cancelled() {
        return;
    }
    let Ok(obj_path) = ObjectPath::try_from(path) else {
        return;
    };
    conn.call_with_options::<_, ()>(
        Some(REGISTRAR_BUS_NAME),
        REGISTRAR_PATH,
        Some(REGISTRAR_INTERFACE),
        "RegisterWindow",
        &(xwindow, obj_path),
        RPC_TIMEOUT,
        Some(cancel.wakeup.as_fd()),
        false,
    )
    .ok();
}

fn registrar_unregister_window(conn: &Connection, cancel: &CancelSignal, xwindow: u32) {
    if cancel.is_cancelled() {
        return;
    }
    conn.call_with_options::<_, ()>(
        Some(REGISTRAR_BUS_NAME),
        REGISTRAR_PATH,
        Some(REGISTRAR_INTERFACE),
        "UnregisterWindow",
        &(xwindow,),
        UNREGISTER_TIMEOUT,
        Some(cancel.wakeup.as_fd()),
        false,
    )
    .ok();
}

fn fail_pending_registrations(receiver: &WakeReceiver<BusCommand>) {
    while let TryRecv::Item(cmd) = receiver.try_recv() {
        if let BusCommand::Register { status, wake, .. } = cmd {
            status.mark_disconnected();
            wake_safely(&wake);
        }
    }
}

fn setup_bus(cancel: &CancelSignal) -> Option<(Connection, String, SubscriptionId, bool)> {
    if cancel.is_cancelled() {
        return None;
    }
    let conn = Connection::session_timeout(RPC_TIMEOUT).ok()?;
    if cancel.is_cancelled() {
        conn.close();
        return None;
    }
    let Some(unique_name) = conn.unique_name().map(str::to_owned) else {
        conn.close();
        return None;
    };
    // Subscribe before querying `NameHasOwner` so a concurrent registrar start or stop cannot slip
    // between the probe and the signal stream.
    let rule = MatchRule::signal()
        .sender(DBUS_NAME)
        .path(DBUS_PATH)
        .interface(DBUS_NAME)
        .member("NameOwnerChanged")
        .arg(0, REGISTRAR_BUS_NAME);
    let owners = match conn.subscribe(rule, RPC_TIMEOUT) {
        Ok(sub) => sub,
        Err(_) => {
            conn.close();
            return None;
        }
    };
    let has_owner = conn
        .call_with_options::<_, bool>(
            Some(DBUS_NAME),
            DBUS_PATH,
            Some(DBUS_NAME),
            "NameHasOwner",
            &(REGISTRAR_BUS_NAME,),
            RPC_TIMEOUT,
            Some(cancel.wakeup.as_fd()),
            false,
        )
        .unwrap_or(false);
    if cancel.is_cancelled() {
        conn.close();
        return None;
    }
    Some((conn, unique_name, owners, has_owner))
}

fn handle_command(
    conn: &Connection,
    cancel: &CancelSignal,
    windows: &mut FxHashMap<u64, RegisteredWindow>,
    registrar_owned: bool,
    cmd: BusCommand,
) {
    match cmd {
        BusCommand::Register { id, path, model, x11_window_id, status, wake } => {
            conn.serve_at(path.as_str(), MenuIface { model });
            status.set_served(true);
            status.set_registrar_owned(registrar_owned);
            windows.insert(
                id,
                RegisteredWindow { path: path.clone(), x11_window_id, status, wake: wake.clone() },
            );
            wake_safely(&wake);
            if registrar_owned && let Some(xwindow) = x11_window_id {
                registrar_register_window(conn, cancel, xwindow, &path);
            }
        }
        BusCommand::Unregister { id, path } => {
            let removed = windows.remove(&id);
            if let Some(entry) = &removed {
                entry.status.set_served(false);
                entry.status.set_registrar_owned(false);
            }
            conn.remove_interface(path.as_str(), DBUSMENU_INTERFACE);
            if registrar_owned && let Some(xwindow) = removed.and_then(|w| w.x11_window_id) {
                registrar_unregister_window(conn, cancel, xwindow);
            }
        }
        BusCommand::LayoutUpdated { id, revision, parent } => {
            if let Some(entry) = windows.get(&id) {
                conn.emit_signal(
                    None,
                    entry.path.as_str(),
                    DBUSMENU_INTERFACE,
                    "LayoutUpdated",
                    &(revision, parent),
                )
                .ok();
            }
        }
        BusCommand::PropertiesUpdated { id, props } => {
            if let Some(entry) = windows.get(&id) {
                let updated_props: Vec<(i32, VarDict)> = props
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
                conn.emit_signal(
                    None,
                    entry.path.as_str(),
                    DBUSMENU_INTERFACE,
                    "ItemsPropertiesUpdated",
                    &(updated_props, removed_props),
                )
                .ok();
            }
        }
    }
}

fn spawn_worker(
    bus_name: Arc<Mutex<Option<String>>>,
    exited: Arc<AtomicBool>,
) -> Result<(WakeSender<BusCommand>, Arc<CancelSignal>, mpsc::Receiver<()>, JoinHandle<()>), String> {
    let (commands, receiver) = wake_channel::<BusCommand>().map_err(|e| e.to_string())?;
    let cancel = Arc::new(CancelSignal::new().map_err(|e| e.to_string())?);
    let worker_cancel = Arc::clone(&cancel);
    let (done_tx, done_rx) = mpsc::sync_channel::<()>(1);
    let worker = std::thread::Builder::new()
        .name("rune-appmenu".into())
        .spawn(move || {
            let Some((conn, unique_name, owners, mut registrar_owned)) = setup_bus(&worker_cancel)
            else {
                exited.store(true, Ordering::Release);
                fail_pending_registrations(&receiver);
                done_tx.send(()).ok();
                return;
            };
            *crate::sync::lock_unpoisoned(&bus_name) = Some(unique_name);

            let mut windows: FxHashMap<u64, RegisteredWindow> = FxHashMap::default();
            'worker: while !worker_cancel.is_cancelled() {
                receiver.clear_wakeup();
                loop {
                    match receiver.try_recv() {
                        TryRecv::Item(cmd) => {
                            handle_command(&conn, &worker_cancel, &mut windows, registrar_owned, cmd);
                        }
                        TryRecv::Empty => break,
                        TryRecv::Closed => break 'worker,
                    }
                }

                let mut did_owner_rpc = false;
                while let Some(changed) = conn.try_next_signal(owners) {
                    if let Ok((name, _, new_owner)) =
                        changed.decode_body::<(String, String, String)>()
                        && let Some(owned) = classify_registrar_owner_change(&name, &new_owner)
                    {
                        let prev = registrar_owned;
                        registrar_owned = owned;
                        if owned {
                            for entry in windows.values() {
                                if let Some(xwindow) = entry.x11_window_id {
                                    did_owner_rpc = true;
                                    registrar_register_window(
                                        &conn,
                                        &worker_cancel,
                                        xwindow,
                                        &entry.path,
                                    );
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
                if did_owner_rpc {
                    continue;
                }

                let mut sources = [
                    PollSource::read(conn.as_fd()),
                    PollSource::read(receiver.as_fd()),
                    PollSource::read(worker_cancel.wakeup.as_fd()),
                ];
                if poll_until(&mut sources, None).is_err() || worker_cancel.is_cancelled() {
                    break;
                }
                if sources[0].is_readable() && conn.pump_incoming().is_err() {
                    break;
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
            conn.close();
            done_tx.send(()).ok();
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
    if let Some(stale) = slot.take() {
        stale.cancel.cancel();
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
        bus.cancel.cancel();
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
#[doc(hidden)] pub fn shutdown() {
    let taken = crate::sync::lock_unpoisoned(&BUS).take();
    if let Some(bus) = taken {
        bus.cancel.cancel();
    }
}

/// One window's active `com.canonical.dbusmenu` registration on the shared `"rune-appmenu"`
/// session worker. Registration is non-blocking; the worker updates `status` and fires `wake`
/// once `/MenuBar/<id>` is served or if the session bus disconnects.
#[doc(hidden)] pub struct BusRegistration {
    bus_id: u64,
    id: u64,
    bus_name: Arc<Mutex<Option<String>>>,
    object_path: String,
    status: Arc<WindowBusStatus>,
    commands: WakeSender<BusCommand>,
}

impl BusRegistration {
    #[doc(hidden)] pub fn new(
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

    #[doc(hidden)] pub fn bus_name(&self) -> Option<String> {
        crate::sync::lock_unpoisoned(&self.bus_name).clone()
    }

    #[doc(hidden)] pub fn object_path(&self) -> &str {
        &self.object_path
    }

    #[doc(hidden)] pub fn is_served(&self) -> bool {
        self.status.is_served()
    }

    #[doc(hidden)] pub fn is_registrar_owned(&self) -> bool {
        self.status.is_registrar_owned()
    }

    #[doc(hidden)] pub fn is_disconnected(&self) -> bool {
        self.status.is_disconnected()
    }

    #[doc(hidden)] pub fn emit_layout_updated(&self, revision: u32, parent: i32) {
        if !self.is_served() {
            return;
        }
        self.commands
            .try_send(BusCommand::LayoutUpdated { id: self.id, revision, parent })
            .ok();
    }

    #[doc(hidden)] pub fn emit_properties_updated(&self, props: PropUpdates) {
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
