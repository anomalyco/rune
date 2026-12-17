//! Session D-Bus worker for Linux Unity `LauncherEntry` updates and optional cross-process
//! queued-name aggregation over `rune-dbus`.

use std::collections::HashMap;
use std::sync::OnceLock;
use std::time::Duration;

use rune_dbus::{
    CallContext, Connection, DbusDecode, Decoder, EncodedBody, Interface, MatchRule, MethodError,
    PollSource, SubscriptionId, TryRecv, Value, WakeReceiver, WakeSender, fdo, poll_until,
    wake_channel,
};

use super::linux::{
    AGGREGATOR_INTERFACE, AGGREGATOR_NAMESPACE, LAUNCHER_INTERFACE, LAUNCHER_SIGNAL,
    LauncherEntryState, LauncherUpdate, LauncherValue, PeerAction, PeerAggregator,
    coordinator_bus_name, coordinator_object_path, launcher_app_uri, launcher_object_path,
};

const DBUS_NAME: &str = "org.freedesktop.DBus";
const DBUS_PATH: &str = "/org/freedesktop/DBus";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const RPC_TIMEOUT: Duration = Duration::from_secs(2);

enum WorkerEvent {
    Updates { updates: Vec<LauncherUpdate>, multiprocess: bool },
    SetMultiprocess(bool),
    PeerReport { desktop_id: String, sender: String, contribution: LauncherEntryState },
    PeerClear { desktop_id: String, sender: String },
}

static WORKER: OnceLock<Option<WakeSender<WorkerEvent>>> = OnceLock::new();

fn worker() -> Option<&'static WakeSender<WorkerEvent>> {
    WORKER
        .get_or_init(|| {
            let (tx, rx) = wake_channel().ok()?;
            let worker_tx = tx.clone();
            std::thread::Builder::new()
                .name("rune-taskbar-dbus".into())
                .spawn(move || run(worker_tx, rx))
                .ok()?;
            Some(tx)
        })
        .as_ref()
}

#[doc(hidden)] pub fn dispatch_updates(updates: Vec<LauncherUpdate>, multiprocess: bool) {
    if let Some(tx) = worker() {
        tx.try_send(WorkerEvent::Updates { updates, multiprocess }).ok();
    }
}

#[doc(hidden)] pub fn set_multiprocess_if_running(enabled: bool) {
    if let Some(Some(tx)) = WORKER.get() {
        tx.try_send(WorkerEvent::SetMultiprocess(enabled)).ok();
    }
}

/// Encodes `state` into the `a{sv}` D-Bus variant dictionary expected by
/// `com.canonical.Unity.LauncherEntry.Update`.
#[doc(hidden)] pub fn encode_properties(state: LauncherEntryState) -> HashMap<&'static str, Value> {
    state
        .encode_properties()
        .into_iter()
        .map(|(key, val)| {
            let wire = match val {
                LauncherValue::I64(n) => Value::from(n),
                LauncherValue::Bool(b) => Value::from(b),
                LauncherValue::F64(p) => Value::from(p),
            };
            (key, wire)
        })
        .collect()
}

/// Builds a `com.canonical.Unity.LauncherEntry.Update(sa{sv})` D-Bus signal message for
/// `desktop_id` and `state`.
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn build_update_signal(
    desktop_id: &str,
    state: LauncherEntryState,
) -> Option<rune_dbus::Result<rune_dbus::Message>> {
    let uri = launcher_app_uri(desktop_id)?;
    let path = launcher_object_path(desktop_id)?;
    let props = encode_properties(state);
    Some(rune_dbus::Message::signal(
        1,
        None,
        path.as_str(),
        LAUNCHER_INTERFACE,
        LAUNCHER_SIGNAL,
        &(uri, props),
    ))
}

struct AggregatorIface {
    desktop_id: String,
    events: WakeSender<WorkerEvent>,
}

impl Interface for AggregatorIface {
    fn name(&self) -> &'static str {
        AGGREGATOR_INTERFACE
    }

    fn introspect_methods(&self, out: &mut String) {
        out.push_str(
            "    <method name=\"Report\"><arg name=\"count\" type=\"x\" direction=\"in\"/><arg name=\"progress_rank\" type=\"y\" direction=\"in\"/><arg name=\"urgent\" type=\"b\" direction=\"in\"/></method>\n\
             \x20   <method name=\"Clear\"/>\n",
        );
    }

    fn expected_method_signature(&self, member: &str) -> Option<&'static str> {
        match member {
            "Report" => Some("xyb"),
            "Clear" => Some(""),
            _ => None,
        }
    }

    fn call(
        &self,
        ctx: &CallContext<'_>,
        member: &str,
        args: &mut Decoder<'_>,
    ) -> Result<EncodedBody, MethodError> {
        match member {
            "Report" => {
                let count = i64::decode(args)?;
                let progress_rank = u8::decode(args)?;
                let urgent = bool::decode(args)?;
                if let Some(sender) = ctx.sender().map(str::to_owned) {
                    let contribution = LauncherEntryState::from_wire(count, progress_rank, urgent);
                    self.events
                        .try_send(WorkerEvent::PeerReport {
                            desktop_id: self.desktop_id.clone(),
                            sender,
                            contribution,
                        })
                        .ok();
                }
                Ok(EncodedBody::empty())
            }
            "Clear" => {
                if let Some(sender) = ctx.sender().map(str::to_owned) {
                    self.events
                        .try_send(WorkerEvent::PeerClear {
                            desktop_id: self.desktop_id.clone(),
                            sender,
                        })
                        .ok();
                }
                Ok(EncodedBody::empty())
            }
            _ => Err(MethodError::unknown_method(member)),
        }
    }
}

struct EntryRuntime {
    desktop_id: String,
    app_uri: String,
    launcher_path: String,
    bus_name: String,
    agg_path: String,
    served: bool,
    machine: PeerAggregator,
}

impl EntryRuntime {
    fn new(desktop_id: String) -> Option<Self> {
        let app_uri = launcher_app_uri(&desktop_id)?;
        let launcher_path = launcher_object_path(&desktop_id)?;
        let bus_name = coordinator_bus_name(&desktop_id)?;
        let agg_path = coordinator_object_path(&desktop_id)?;
        Some(Self {
            desktop_id,
            app_uri,
            launcher_path,
            bus_name,
            agg_path,
            served: false,
            machine: PeerAggregator::new(),
        })
    }
}

fn setup_session() -> rune_dbus::Result<(Connection, SubscriptionId, SubscriptionId)> {
    let conn = Connection::session_timeout(CONNECT_TIMEOUT)?;
    let owner_rule = MatchRule::signal()
        .sender(DBUS_NAME)
        .interface(DBUS_NAME)
        .path(DBUS_PATH)
        .member("NameOwnerChanged")
        .arg0namespace(AGGREGATOR_NAMESPACE);
    let coord_owners = match conn.subscribe(owner_rule, CONNECT_TIMEOUT) {
        Ok(sub) => sub,
        Err(e) => {
            conn.close();
            return Err(e);
        }
    };
    let disconnect_rule = MatchRule::signal()
        .sender(DBUS_NAME)
        .interface(DBUS_NAME)
        .path(DBUS_PATH)
        .member("NameOwnerChanged")
        .arg(2, "");
    let disconnects = match conn.subscribe(disconnect_rule, CONNECT_TIMEOUT) {
        Ok(sub) => sub,
        Err(e) => {
            conn.close();
            return Err(e);
        }
    };
    Ok((conn, coord_owners, disconnects))
}

fn run(events_tx: WakeSender<WorkerEvent>, events_rx: WakeReceiver<WorkerEvent>) {
    let Ok((conn, coord_owners, disconnects)) = setup_session() else {
        // No reachable session bus: degrade silently as a no-op without blocking UI.
        return;
    };
    let my_unique_name = conn.unique_name().unwrap_or_default().to_owned();
    let mut entries: HashMap<String, EntryRuntime> = HashMap::new();
    let mut bus_to_desktop: HashMap<String, String> = HashMap::new();
    let mut multiprocess = false;

    'worker: loop {
        events_rx.clear_wakeup();
        loop {
            match events_rx.try_recv() {
                TryRecv::Item(WorkerEvent::Updates { updates, multiprocess: want_multi }) => {
                    if multiprocess != want_multi {
                        multiprocess = want_multi;
                        for entry in entries.values_mut() {
                            let actions = entry.machine.set_multiprocess(multiprocess);
                            execute_actions(&conn, &events_tx, entry, actions);
                        }
                    }
                    for update in updates {
                        let is_new = !entries.contains_key(&update.desktop_id);
                        if is_new {
                            let Some(entry) = EntryRuntime::new(update.desktop_id.clone()) else {
                                continue;
                            };
                            bus_to_desktop.insert(entry.bus_name.clone(), entry.desktop_id.clone());
                            entries.insert(update.desktop_id.clone(), entry);
                        }
                        if let Some(entry) = entries.get_mut(&update.desktop_id) {
                            if is_new && multiprocess {
                                let prep = entry.machine.set_multiprocess(true);
                                let local = entry.machine.set_local(update.state);
                                execute_actions(&conn, &events_tx, entry, prep);
                                execute_actions(&conn, &events_tx, entry, local);
                            } else {
                                let actions = entry.machine.set_local(update.state);
                                execute_actions(&conn, &events_tx, entry, actions);
                            }
                        }
                    }
                }
                TryRecv::Item(WorkerEvent::SetMultiprocess(want_multi)) => {
                    if multiprocess != want_multi {
                        multiprocess = want_multi;
                        for entry in entries.values_mut() {
                            let actions = entry.machine.set_multiprocess(multiprocess);
                            execute_actions(&conn, &events_tx, entry, actions);
                        }
                    }
                }
                TryRecv::Item(WorkerEvent::PeerReport { desktop_id, sender, contribution }) => {
                    if let Some(entry) = entries.get_mut(&desktop_id) {
                        let actions =
                            entry.machine.on_peer_report(&sender, &my_unique_name, contribution);
                        execute_actions(&conn, &events_tx, entry, actions);
                    }
                }
                TryRecv::Item(WorkerEvent::PeerClear { desktop_id, sender }) => {
                    if let Some(entry) = entries.get_mut(&desktop_id) {
                        let actions = entry.machine.on_peer_clear(&sender, &my_unique_name);
                        execute_actions(&conn, &events_tx, entry, actions);
                    }
                }
                TryRecv::Empty => break,
                TryRecv::Closed => break 'worker,
            }
        }

        let mut did_disconnect_rpc = false;
        while let Some(msg) = conn.try_next_signal(coord_owners) {
            if let Ok((name, _, new_owner)) = msg.decode_body::<(String, String, String)>()
                && let Some(desktop_id) = bus_to_desktop.get(&name)
                && let Some(entry) = entries.get_mut(desktop_id)
            {
                let actions = entry.machine.on_owner_changed(&new_owner, &my_unique_name);
                if !actions.is_empty() {
                    did_disconnect_rpc = true;
                    execute_actions(&conn, &events_tx, entry, actions);
                }
            }
        }
        while let Some(msg) = conn.try_next_signal(disconnects) {
            if let Ok((name, old_owner, new_owner)) = msg.decode_body::<(String, String, String)>()
                && new_owner.is_empty()
            {
                let vanished = if old_owner.starts_with(':') { &old_owner } else { &name };
                if vanished.starts_with(':') {
                    for entry in entries.values_mut() {
                        let actions = entry.machine.on_name_removed(vanished);
                        if !actions.is_empty() {
                            did_disconnect_rpc = true;
                            execute_actions(&conn, &events_tx, entry, actions);
                        }
                    }
                }
            }
        }
        if did_disconnect_rpc {
            continue;
        }

        let mut sources = [
            PollSource::read(conn.as_fd()),
            PollSource::read(events_rx.as_fd()),
        ];
        if poll_until(&mut sources, None).is_err() {
            break 'worker;
        }
        if sources[0].is_readable() && conn.pump_incoming().is_err() {
            break 'worker;
        }
    }
    conn.close();
}

fn execute_actions(
    conn: &Connection,
    events_tx: &WakeSender<WorkerEvent>,
    entry: &mut EntryRuntime,
    actions: Vec<PeerAction>,
) {
    for action in actions {
        match action {
            PeerAction::AcquireQueuedName => {
                if !entry.served {
                    let iface = AggregatorIface {
                        desktop_id: entry.desktop_id.clone(),
                        events: events_tx.clone(),
                    };
                    conn.serve_at(entry.agg_path.as_str(), iface);
                    entry.served = true;
                }
                let is_owner = match conn.request_name(entry.bus_name.as_str(), 0, RPC_TIMEOUT) {
                    Ok(
                        fdo::REQUEST_NAME_REPLY_PRIMARY_OWNER
                        | fdo::REQUEST_NAME_REPLY_ALREADY_OWNER,
                    ) => true,
                    Ok(fdo::REQUEST_NAME_REPLY_IN_QUEUE | fdo::REQUEST_NAME_REPLY_EXISTS) => false,
                    // If name acquisition failed transiently, fall back to emitting directly rather
                    // than dropping local updates.
                    Ok(_) | Err(_) => true,
                };
                let follow_up = entry.machine.on_name_requested(is_owner);
                for next in follow_up {
                    execute_leaf(conn, entry, next);
                }
            }
            PeerAction::ReleaseQueuedName => {
                conn.release_name(entry.bus_name.as_str(), RPC_TIMEOUT).ok();
                if entry.served {
                    conn.remove_interface(entry.agg_path.as_str(), AGGREGATOR_INTERFACE);
                    entry.served = false;
                }
            }
            leaf => execute_leaf(conn, entry, leaf),
        }
    }
}

fn execute_leaf(conn: &Connection, entry: &EntryRuntime, action: PeerAction) {
    match action {
        PeerAction::EmitSignal(state) => {
            let props = encode_properties(state);
            conn.emit_signal(
                None,
                entry.launcher_path.as_str(),
                LAUNCHER_INTERFACE,
                LAUNCHER_SIGNAL,
                &(&entry.app_uri, props),
            )
            .ok();
        }
        PeerAction::SendReport(state) => {
            let wire = state.to_wire();
            conn.call::<_, ()>(
                Some(entry.bus_name.as_str()),
                entry.agg_path.as_str(),
                Some(AGGREGATOR_INTERFACE),
                "Report",
                &wire,
                RPC_TIMEOUT,
            )
            .ok();
        }
        PeerAction::SendClear => {
            conn.call::<_, ()>(
                Some(entry.bus_name.as_str()),
                entry.agg_path.as_str(),
                Some(AGGREGATOR_INTERFACE),
                "Clear",
                &(),
                RPC_TIMEOUT,
            )
            .ok();
        }
        PeerAction::AcquireQueuedName | PeerAction::ReleaseQueuedName => {}
    }
}
