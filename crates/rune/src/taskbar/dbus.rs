//! Session D-Bus worker for Linux Unity `LauncherEntry` updates and optional cross-process
//! queued-name aggregation (`zbus` over `async-io`).

use std::collections::HashMap;
use std::sync::OnceLock;
use std::time::Duration;

use async_channel::{Receiver, Sender, unbounded};
use futures_lite::{FutureExt, StreamExt};
use zbus::fdo::RequestNameReply;
use zbus::message::{Header, Type};
use zbus::zvariant::Value;
use zbus::{Connection, MatchRule, Message, MessageStream, Proxy};

use crate::platform::portal;

use super::linux::{
    AGGREGATOR_INTERFACE, AGGREGATOR_NAMESPACE, LAUNCHER_INTERFACE, LAUNCHER_SIGNAL,
    LauncherEntryState, LauncherUpdate, LauncherValue, PeerAction, PeerAggregator,
    coordinator_bus_name, coordinator_object_path, launcher_app_uri, launcher_object_path,
};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const RPC_TIMEOUT: Duration = Duration::from_secs(2);

enum WorkerEvent {
    Updates { updates: Vec<LauncherUpdate>, multiprocess: bool },
    SetMultiprocess(bool),
    PeerReport { desktop_id: String, sender: String, contribution: LauncherEntryState },
    PeerClear { desktop_id: String, sender: String },
}

static WORKER: OnceLock<Option<Sender<WorkerEvent>>> = OnceLock::new();

fn worker() -> Option<&'static Sender<WorkerEvent>> {
    WORKER
        .get_or_init(|| {
            let (tx, rx) = unbounded();
            let worker_tx = tx.clone();
            std::thread::Builder::new()
                .name("rune-taskbar-dbus".into())
                .spawn(move || async_io::block_on(run(worker_tx, rx)))
                .ok()?;
            Some(tx)
        })
        .as_ref()
}

pub(super) fn dispatch_updates(updates: Vec<LauncherUpdate>, multiprocess: bool) {
    if let Some(tx) = worker() {
        tx.try_send(WorkerEvent::Updates { updates, multiprocess }).ok();
    }
}

pub(super) fn set_multiprocess_if_running(enabled: bool) {
    if let Some(Some(tx)) = WORKER.get() {
        tx.try_send(WorkerEvent::SetMultiprocess(enabled)).ok();
    }
}

/// Encodes `state` into the `a{sv}` D-Bus variant dictionary expected by
/// `com.canonical.Unity.LauncherEntry.Update`.
pub(super) fn encode_properties(state: LauncherEntryState) -> HashMap<&'static str, Value<'static>> {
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
#[cfg(test)]
pub(super) fn build_update_signal(
    desktop_id: &str,
    state: LauncherEntryState,
) -> Option<zbus::Result<Message>> {
    let uri = launcher_app_uri(desktop_id)?;
    let path = launcher_object_path(desktop_id)?;
    let props = encode_properties(state);
    Some(
        Message::signal(path.as_str(), LAUNCHER_INTERFACE, LAUNCHER_SIGNAL)
            .and_then(|builder| builder.build(&(uri, props))),
    )
}

struct AggregatorIface {
    desktop_id: String,
    events: Sender<WorkerEvent>,
}

#[zbus::interface(name = "dev.rune.TaskbarBadge.Aggregator")]
impl AggregatorIface {
    fn report(
        &self,
        #[zbus(header)] header: Header<'_>,
        count: i64,
        progress_rank: u8,
        urgent: bool,
    ) {
        let Some(sender) = header.sender().map(|s| s.as_str().to_owned()) else { return };
        let contribution = LauncherEntryState::from_wire(count, progress_rank, urgent);
        self.events
            .try_send(WorkerEvent::PeerReport {
                desktop_id: self.desktop_id.clone(),
                sender,
                contribution,
            })
            .ok();
    }

    fn clear(&self, #[zbus(header)] header: Header<'_>) {
        let Some(sender) = header.sender().map(|s| s.as_str().to_owned()) else { return };
        self.events
            .try_send(WorkerEvent::PeerClear {
                desktop_id: self.desktop_id.clone(),
                sender,
            })
            .ok();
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

async fn setup_session() -> zbus::Result<(Connection, MessageStream, zbus::proxy::SignalStream<'static>)> {
    let conn = Connection::session().await?;
    let owner_rule = MatchRule::builder()
        .msg_type(Type::Signal)
        .sender("org.freedesktop.DBus")?
        .interface("org.freedesktop.DBus")?
        .path("/org/freedesktop/DBus")?
        .member("NameOwnerChanged")?
        .arg0ns(AGGREGATOR_NAMESPACE)?
        .build();
    let coord_owners = MessageStream::for_match_rule(owner_rule, &conn, None).await?;
    let bus = Proxy::new(&conn, "org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus").await?;
    let disconnects = bus.receive_signal_with_args("NameOwnerChanged", &[(2, "")]).await?;
    Ok((conn, coord_owners, disconnects))
}

async fn run(events_tx: Sender<WorkerEvent>, events_rx: Receiver<WorkerEvent>) {
    let Some(Ok((conn, mut coord_owners, mut disconnects))) =
        portal::timeout(CONNECT_TIMEOUT, Box::pin(setup_session())).await
    else {
        // No reachable session bus: degrade silently as a no-op without blocking UI.
        return;
    };
    let my_unique_name = conn.unique_name().map(|n| n.as_str().to_owned()).unwrap_or_default();
    let mut entries: HashMap<String, EntryRuntime> = HashMap::new();
    let mut bus_to_desktop: HashMap<String, String> = HashMap::new();
    let mut multiprocess = false;

    enum Wake {
        Event(Option<WorkerEvent>),
        CoordOwner(Option<zbus::Result<Message>>),
        Disconnect(Option<Message>),
    }

    loop {
        let next = async { Wake::Event(events_rx.recv().await.ok()) }
            .or(async { Wake::CoordOwner(coord_owners.next().await) })
            .or(async { Wake::Disconnect(disconnects.next().await) })
            .await;

        match next {
            Wake::Event(Some(WorkerEvent::Updates { updates, multiprocess: want_multi })) => {
                if multiprocess != want_multi {
                    multiprocess = want_multi;
                    for entry in entries.values_mut() {
                        let actions = entry.machine.set_multiprocess(multiprocess);
                        run_actions(&conn, &events_tx, entry, actions).await;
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
                            run_actions(&conn, &events_tx, entry, prep).await;
                            run_actions(&conn, &events_tx, entry, local).await;
                        } else {
                            let actions = entry.machine.set_local(update.state);
                            run_actions(&conn, &events_tx, entry, actions).await;
                        }
                    }
                }
            }
            Wake::Event(Some(WorkerEvent::SetMultiprocess(want_multi))) => {
                if multiprocess != want_multi {
                    multiprocess = want_multi;
                    for entry in entries.values_mut() {
                        let actions = entry.machine.set_multiprocess(multiprocess);
                        run_actions(&conn, &events_tx, entry, actions).await;
                    }
                }
            }
            Wake::Event(Some(WorkerEvent::PeerReport { desktop_id, sender, contribution })) => {
                if let Some(entry) = entries.get_mut(&desktop_id) {
                    let actions = entry.machine.on_peer_report(&sender, &my_unique_name, contribution);
                    run_actions(&conn, &events_tx, entry, actions).await;
                }
            }
            Wake::Event(Some(WorkerEvent::PeerClear { desktop_id, sender })) => {
                if let Some(entry) = entries.get_mut(&desktop_id) {
                    let actions = entry.machine.on_peer_clear(&sender, &my_unique_name);
                    run_actions(&conn, &events_tx, entry, actions).await;
                }
            }
            Wake::CoordOwner(Some(Ok(msg))) => {
                if let Ok((name, _, new_owner)) = msg.body().deserialize::<(String, String, String)>()
                    && let Some(desktop_id) = bus_to_desktop.get(&name)
                    && let Some(entry) = entries.get_mut(desktop_id)
                {
                    let actions = entry.machine.on_owner_changed(&new_owner, &my_unique_name);
                    run_actions(&conn, &events_tx, entry, actions).await;
                }
            }
            Wake::CoordOwner(Some(Err(_))) => {}
            Wake::Disconnect(Some(msg)) => {
                if let Ok((name, old_owner, new_owner)) = msg.body().deserialize::<(String, String, String)>()
                    && new_owner.is_empty()
                {
                    let vanished = if old_owner.starts_with(':') { &old_owner } else { &name };
                    if vanished.starts_with(':') {
                        for entry in entries.values_mut() {
                            let actions = entry.machine.on_name_removed(vanished);
                            run_actions(&conn, &events_tx, entry, actions).await;
                        }
                    }
                }
            }
            Wake::Event(None) | Wake::CoordOwner(None) | Wake::Disconnect(None) => break,
        }
    }
}

/// Boxes non-empty D-Bus action batches so `execute_actions` stays off `run`'s steady-state future.
async fn run_actions(
    conn: &Connection,
    events_tx: &Sender<WorkerEvent>,
    entry: &mut EntryRuntime,
    actions: Vec<PeerAction>,
) {
    if !actions.is_empty() {
        Box::pin(execute_actions(conn, events_tx, entry, actions)).await;
    }
}

async fn execute_actions(
    conn: &Connection,
    events_tx: &Sender<WorkerEvent>,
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
                    if conn.object_server().at(entry.agg_path.as_str(), iface).await.is_ok() {
                        entry.served = true;
                    }
                }
                let reply = portal::timeout(
                    RPC_TIMEOUT,
                    conn.request_name_with_flags(entry.bus_name.as_str(), Default::default()),
                )
                .await;
                let is_owner = match reply {
                    Some(Ok(RequestNameReply::PrimaryOwner | RequestNameReply::AlreadyOwner)) => true,
                    Some(Ok(RequestNameReply::InQueue | RequestNameReply::Exists)) => false,
                    // If name acquisition failed transiently, fall back to emitting directly rather
                    // than dropping local updates.
                    Some(Err(_)) | None => true,
                };
                let follow_up = entry.machine.on_name_requested(is_owner);
                for next in follow_up {
                    execute_leaf(conn, entry, next).await;
                }
            }
            PeerAction::ReleaseQueuedName => {
                portal::timeout(RPC_TIMEOUT, conn.release_name(entry.bus_name.as_str())).await;
                if entry.served {
                    conn.object_server()
                        .remove::<AggregatorIface, _>(entry.agg_path.as_str())
                        .await
                        .ok();
                    entry.served = false;
                }
            }
            leaf => execute_leaf(conn, entry, leaf).await,
        }
    }
}

async fn execute_leaf(conn: &Connection, entry: &EntryRuntime, action: PeerAction) {
    match action {
        PeerAction::EmitSignal(state) => {
            let props = encode_properties(state);
            portal::timeout(
                RPC_TIMEOUT,
                conn.emit_signal(
                    Option::<&str>::None,
                    entry.launcher_path.as_str(),
                    LAUNCHER_INTERFACE,
                    LAUNCHER_SIGNAL,
                    &(&entry.app_uri, props),
                ),
            )
            .await;
        }
        PeerAction::SendReport(state) => {
            let wire = state.to_wire();
            portal::timeout(
                RPC_TIMEOUT,
                conn.call_method(
                    Some(entry.bus_name.as_str()),
                    entry.agg_path.as_str(),
                    Some(AGGREGATOR_INTERFACE),
                    "Report",
                    &wire,
                ),
            )
            .await;
        }
        PeerAction::SendClear => {
            portal::timeout(
                RPC_TIMEOUT,
                conn.call_method(
                    Some(entry.bus_name.as_str()),
                    entry.agg_path.as_str(),
                    Some(AGGREGATOR_INTERFACE),
                    "Clear",
                    &(),
                ),
            )
            .await;
        }
        PeerAction::AcquireQueuedName | PeerAction::ReleaseQueuedName => {}
    }
}