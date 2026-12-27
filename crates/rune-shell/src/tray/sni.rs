//! StatusNotifierItem (`org.kde.StatusNotifierItem`) with a `com.canonical.dbusmenu` menu, on
//! its own session-bus connection and synchronous worker thread. The watcher is asked to show the
//! item, again whenever a new watcher takes the name (a bar that starts later or restarts).
//! `TraySpec::accept_file_drops` is unsupported on Linux StatusNotifierItem and ignored as a no-op.

use super::{
    DBUSMENU_ROOT as ROOT, DbusMenu, DbusMenuValue, Handler, MAX_SUBMENU_DEPTH, TrayError,
    TrayEvent, TrayIcon, TrayItem, TraySpec,
    sni_state::{
        HostInput, HostState, SniModel, SniPixmaps, SniSignal, classify_watcher_owner_change,
    },
};
use crate::platform::portal;
use rune_dbus::{
    CallContext, Connection, DbusDecode, Decoder, EncodedBody, Interface, MatchRule, MethodError,
    ObjectPath, PollSource, Signature, SubscriptionId, TryRecv, Value, VarDict, WakeSender,
    Wakeup, dbus_properties, poll_until, wake_channel,
};
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::JoinHandle;
use std::time::Duration;

#[doc(hidden)] pub const ITEM_PATH: &str = "/StatusNotifierItem";
#[doc(hidden)] pub const ITEM_IFACE: &str = "org.kde.StatusNotifierItem";
#[doc(hidden)] pub const MENU_PATH: &str = "/MenuBar";
#[doc(hidden)] pub const MENU_IFACE: &str = "com.canonical.dbusmenu";
#[doc(hidden)] pub const DBUS_NAME: &str = "org.freedesktop.DBus";
#[doc(hidden)] pub const DBUS_PATH: &str = "/org/freedesktop/DBus";
#[doc(hidden)] pub const WATCHER: &str = "org.kde.StatusNotifierWatcher";
#[doc(hidden)] pub const WATCHER_PATH: &str = "/StatusNotifierWatcher";
#[doc(hidden)] pub const PROPS_IFACE: &str = "org.freedesktop.DBus.Properties";
#[doc(hidden)] pub const RPC_TIMEOUT: Duration = Duration::from_secs(5);
#[doc(hidden)] pub const SHUTDOWN_JOIN_TIMEOUT: Duration = Duration::from_millis(250);

#[doc(hidden)] pub type Pixmaps = SniPixmaps;
/// One dbusmenu node, `(ia{sv}av)`; children are variants holding the same shape.
#[doc(hidden)] pub type Layout = (i32, VarDict, Vec<Value>);

#[doc(hidden)] pub type Model = SniModel;
#[doc(hidden)] pub type Shared = Arc<Mutex<Model>>;
#[doc(hidden)] pub type Command = SniSignal;

#[doc(hidden)] pub struct StopSignal {
    #[doc(hidden)] pub stopped: AtomicBool,
    #[doc(hidden)] pub wakeup: Wakeup,
    #[doc(hidden)] pub conn: Mutex<Option<Connection>>,
}

impl StopSignal {
    #[doc(hidden)] pub fn new() -> std::io::Result<Self> {
        Ok(Self { stopped: AtomicBool::new(false), wakeup: Wakeup::new()?, conn: Mutex::new(None) })
    }

    #[doc(hidden)] pub fn attach_conn(&self, conn: &Connection) {
        let mut slot = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        if self.is_stopped() {
            drop(slot);
            conn.close();
            return;
        }
        *slot = Some(conn.clone());
    }

    #[doc(hidden)] pub fn stop(&self) {
        self.stopped.store(true, Ordering::Release);
        self.wakeup.wake();
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(conn) = conn { conn.close(); }
    }

    #[doc(hidden)] pub fn is_stopped(&self) -> bool { self.stopped.load(Ordering::Acquire) }
}

/// Live tray stop handles so exit (`tray::remove_all`) can close every StatusNotifierItem
/// D-Bus connection immediately before any warm-up drain wait, without waiting for `Tray::drop`.
#[doc(hidden)] pub static LIVE: Mutex<Vec<(u64, Arc<StopSignal>)>> = Mutex::new(Vec::new());
#[doc(hidden)] pub static NEXT_ID: AtomicU64 = AtomicU64::new(1);

#[doc(hidden)] pub fn remove_all() {
    for (_, stop) in std::mem::take(&mut *LIVE.lock().unwrap_or_else(|e| e.into_inner())) { stop.stop(); }
}

#[doc(hidden)] pub struct Native {
    #[doc(hidden)] pub id: u64,
    #[doc(hidden)] pub model: Shared,
    #[doc(hidden)] pub commands: Option<WakeSender<Command>>,
    #[doc(hidden)] pub stop: Option<Arc<StopSignal>>,
    #[doc(hidden)] pub done: Mutex<Option<mpsc::Receiver<()>>>,
    #[doc(hidden)] pub worker: Option<JoinHandle<()>>,
}

#[doc(hidden)] pub fn backend(e: impl std::fmt::Display) -> TrayError {
    TrayError::Backend(e.to_string())
}

#[doc(hidden)] pub fn dispatch_event(on_event: &Handler, event: TrayEvent) {
    if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| on_event(event))).is_err() {
        eprintln!("rune: tray callback panicked");
    }
}

/// ARGB32 in network byte order, as the spec's `IconPixmap` wants. Every non-empty bitmap on
/// `icon` is included so tray hosts can pick the closest resolution for their panel.
#[doc(hidden)] pub fn pixmaps_from_icon(icon: &TrayIcon) -> Result<Pixmaps, TrayError> {
    let mut pixmaps = Vec::with_capacity(icon.bitmap_count());
    for bitmap in icon.bitmaps() {
        if bitmap.width == 0 || bitmap.height == 0 {
            continue;
        }
        let width = i32::try_from(bitmap.width)
            .map_err(|_| TrayError::Backend("tray icon width overflow".into()))?;
        let height = i32::try_from(bitmap.height)
            .map_err(|_| TrayError::Backend("tray icon height overflow".into()))?;
        let chunks = bitmap.rgba.as_chunks::<4>().0;
        let mut argb = Vec::with_capacity(chunks.len() * 4);
        for &[r, g, b, a] in chunks {
            argb.extend_from_slice(&[a, r, g, b]);
        }
        pixmaps.push((width, height, argb));
    }
    Ok(pixmaps)
}

#[doc(hidden)] pub fn pixmaps_to_value(pixmaps: Pixmaps) -> Value {
    let items = pixmaps
        .into_iter()
        .map(|(w, h, bytes)| Value::Struct(vec![Value::I32(w), Value::I32(h), Value::Bytes(bytes)]))
        .collect();
    Value::Array(Signature::from_static("(iiay)"), items)
}

#[doc(hidden)] pub fn tooltip_to_value(tooltip: String) -> Value {
    Value::Struct(vec![
        Value::Str(String::new()),
        Value::Array(Signature::from_static("(iiay)"), Vec::new()),
        Value::Str(tooltip),
        Value::Str(String::new()),
    ])
}

#[doc(hidden)] pub fn properties(menu: &DbusMenu, id: i32) -> VarDict {
    menu.properties(id)
        .into_iter()
        .map(|(k, v)| {
            let value = match v {
                DbusMenuValue::StaticStr(s) => Value::from(s),
                DbusMenuValue::Str(s) => Value::from(s),
                DbusMenuValue::Bool(b) => Value::from(b),
                DbusMenuValue::Int(i) => Value::from(i),
                DbusMenuValue::Shortcut(s) => Value::Array(
                    Signature::from_static("as"),
                    s.into_iter().map(Value::from).collect(),
                ),
            };
            (k.into(), value)
        })
        .collect()
}

#[doc(hidden)] pub fn layout_to_value((id, props, children): Layout) -> Value {
    Value::Struct(vec![
        Value::I32(id),
        Value::from(props),
        Value::Array(Signature::from_static("v"), children),
    ])
}

#[doc(hidden)] pub fn layout_node(
    menu: &DbusMenu,
    id: i32,
    recursion_depth: i32,
    remaining_levels: usize,
    visited: &mut HashSet<i32>,
) -> Layout {
    let children = if recursion_depth != 0 && remaining_levels > 0 && visited.insert(id) {
        let next_depth = if recursion_depth < 0 { -1 } else { recursion_depth - 1 };
        let out = menu
            .children_of(id)
            .iter()
            .map(|&child| {
                let node = layout_node(menu, child, next_depth, remaining_levels - 1, visited);
                layout_to_value(node)
            })
            .collect();
        visited.remove(&id);
        out
    } else {
        Vec::new()
    };
    (id, properties(menu, id), children)
}

#[doc(hidden)] pub fn layout_with_depth(menu: &DbusMenu, id: i32, recursion_depth: i32) -> Layout {
    let mut visited = HashSet::new();
    layout_node(menu, id, recursion_depth, MAX_SUBMENU_DEPTH + 1, &mut visited)
}

#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn layout(menu: &DbusMenu, id: i32) -> Layout {
    layout_with_depth(menu, id, -1)
}

#[doc(hidden)] pub struct Item {
    #[doc(hidden)] pub model: Shared,
    #[doc(hidden)] pub on_event: Handler,
}

impl Item {
    #[doc(hidden)] pub fn activate(&self) {
        let token = self.model.lock().unwrap_or_else(|e| e.into_inner()).token.take();
        dispatch_event(&self.on_event, TrayEvent::Activate { token });
    }

    #[doc(hidden)] pub fn provide_xdg_activation_token(&self, token: String) {
        self.model.lock().unwrap_or_else(|e| e.into_inner()).token = Some(token);
    }

    #[doc(hidden)] pub fn id(&self) -> String {
        self.model.lock().unwrap_or_else(|e| e.into_inner()).id.clone()
    }

    #[doc(hidden)] pub fn title(&self) -> String {
        self.model.lock().unwrap_or_else(|e| e.into_inner()).title.clone()
    }

    /// A host that resolves the name draws that icon, and may recolour a symbolic one to fit its
    /// panel; one that can't, or gets no name, draws `IconPixmap`.
    #[doc(hidden)] pub fn icon_name(&self) -> String {
        self.model.lock().unwrap_or_else(|e| e.into_inner()).icon_name.clone()
    }

    #[doc(hidden)] pub fn icon_pixmap(&self) -> Pixmaps {
        self.model.lock().unwrap_or_else(|e| e.into_inner()).pixmaps.clone()
    }

    #[doc(hidden)] pub fn tooltip(&self) -> String {
        self.model.lock().unwrap_or_else(|e| e.into_inner()).tooltip.clone()
    }

    #[doc(hidden)] pub fn item_is_menu(&self) -> bool {
        self.model.lock().unwrap_or_else(|e| e.into_inner()).item_is_menu()
    }
}

impl Interface for Item {
    fn name(&self) -> &'static str {
        ITEM_IFACE
    }

    dbus_properties!(
        self,
        get: {
            "Category": "s" => Ok::<_, MethodError>("ApplicationStatus"),
            "Id": "s" => Ok::<_, MethodError>(self.id()),
            "Title": "s" => Ok::<_, MethodError>(self.title()),
            "Status": "s" => Ok::<_, MethodError>("Active"),
            "WindowId": "i" => Ok::<_, MethodError>(0i32),
            "IconName": "s" => Ok::<_, MethodError>(self.icon_name()),
            "IconPixmap": "a(iiay)" => Ok::<_, MethodError>(pixmaps_to_value(self.icon_pixmap())),
            "ToolTip": "(sa(iiay)ss)" => Ok::<_, MethodError>(tooltip_to_value(self.tooltip())),
            "ItemIsMenu": "b" => Ok::<_, MethodError>(self.item_is_menu()),
            "Menu": "o" => Ok::<_, MethodError>(ObjectPath::from_static(MENU_PATH)),
        }
    );

    fn introspect_methods(&self, out: &mut String) {
        out.push_str(
            "    <method name=\"Activate\"><arg name=\"x\" type=\"i\" direction=\"in\"/><arg name=\"y\" type=\"i\" direction=\"in\"/></method>\n\
             \x20   <method name=\"SecondaryActivate\"><arg name=\"x\" type=\"i\" direction=\"in\"/><arg name=\"y\" type=\"i\" direction=\"in\"/></method>\n\
             \x20   <method name=\"ContextMenu\"><arg name=\"x\" type=\"i\" direction=\"in\"/><arg name=\"y\" type=\"i\" direction=\"in\"/></method>\n\
             \x20   <method name=\"Scroll\"><arg name=\"delta\" type=\"i\" direction=\"in\"/><arg name=\"orientation\" type=\"s\" direction=\"in\"/></method>\n\
             \x20   <method name=\"ProvideXdgActivationToken\"><arg name=\"token\" type=\"s\" direction=\"in\"/></method>\n\
             \x20   <signal name=\"NewIcon\"/>\n\
             \x20   <signal name=\"NewTitle\"/>\n\
             \x20   <signal name=\"NewToolTip\"/>\n",
        );
    }

    fn expected_method_signature(&self, member: &str) -> Option<&'static str> {
        match member {
            "Activate" | "SecondaryActivate" | "ContextMenu" => Some("ii"),
            "Scroll" => Some("is"),
            "ProvideXdgActivationToken" => Some("s"),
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
            "Activate" => {
                let _x = i32::decode(args)?;
                let _y = i32::decode(args)?;
                self.activate();
                Ok(EncodedBody::empty())
            }
            "SecondaryActivate" | "ContextMenu" => {
                let _x = i32::decode(args)?;
                let _y = i32::decode(args)?;
                Ok(EncodedBody::empty())
            }
            "Scroll" => {
                let _delta = i32::decode(args)?;
                let _orientation = String::decode(args)?;
                Ok(EncodedBody::empty())
            }
            "ProvideXdgActivationToken" => {
                let token = String::decode(args)?;
                self.provide_xdg_activation_token(token);
                Ok(EncodedBody::empty())
            }
            _ => Err(MethodError::unknown_method(member)),
        }
    }
}

#[doc(hidden)] pub struct Menu {
    #[doc(hidden)] pub model: Shared,
    #[doc(hidden)] pub on_event: Handler,
}

impl Menu {
    #[doc(hidden)] pub fn clicked(&self, id: i32, event: &str) {
        if event != "clicked" || id <= ROOT {
            return;
        }
        let (picked, token) = {
            let mut model = self.model.lock().unwrap_or_else(|e| e.into_inner());
            let Some(picked) = model.menu.action_id(id).map(str::to_owned) else {
                return;
            };
            (picked, model.token.take())
        };
        super::with_menu_activation_token(token, || {
            dispatch_event(&self.on_event, TrayEvent::Menu(picked));
        });
    }

    #[doc(hidden)] pub fn open_root(&self) -> bool {
        let before = self.model.lock().unwrap_or_else(|e| e.into_inner()).menu.revision();
        dispatch_event(&self.on_event, TrayEvent::MenuOpened);
        let after = self.model.lock().unwrap_or_else(|e| e.into_inner()).menu.revision();
        after != before
    }

    #[doc(hidden)] pub fn get_layout(&self, parent_id: i32, recursion_depth: i32, _property_names: Vec<String>) -> (u32, Layout) {
        let model = self.model.lock().unwrap_or_else(|e| e.into_inner());
        (model.menu.revision(), layout_with_depth(&model.menu, parent_id, recursion_depth))
    }

    #[doc(hidden)] pub fn get_group_properties(&self, ids: Vec<i32>, _property_names: Vec<String>) -> Vec<(i32, VarDict)> {
        let model = self.model.lock().unwrap_or_else(|e| e.into_inner());
        // No ids asks for every item.
        let ids = if ids.is_empty() { model.menu.ids().collect() } else { ids };
        ids.into_iter().map(|id| (id, properties(&model.menu, id))).collect()
    }

    #[doc(hidden)] pub fn get_property(&self, id: i32, name: String) -> Result<Value, MethodError> {
        properties(&self.model.lock().unwrap_or_else(|e| e.into_inner()).menu, id)
            .remove(&name)
            .ok_or_else(|| MethodError::invalid_args("no such menu property"))
    }

    #[doc(hidden)] pub fn about_to_show(&self, id: i32) -> bool {
        id == ROOT && self.open_root()
    }

    #[doc(hidden)] pub fn about_to_show_group(&self, ids: Vec<i32>) -> (Vec<i32>, Vec<i32>) {
        if ids.contains(&ROOT) && self.open_root() {
            (vec![ROOT], Vec::new())
        } else {
            (Vec::new(), Vec::new())
        }
    }
}

impl Interface for Menu {
    fn name(&self) -> &'static str {
        MENU_IFACE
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
             \x20   <signal name=\"LayoutUpdated\"><arg name=\"revision\" type=\"u\"/><arg name=\"parent\" type=\"i\"/></signal>\n",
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
                let (rev, node) = self.get_layout(parent_id, recursion_depth, property_names);
                Ok(EncodedBody::encode(&(rev, node))?)
            }
            "GetGroupProperties" => {
                let ids = Vec::<i32>::decode(args)?;
                let property_names = Vec::<String>::decode(args)?;
                let out = self.get_group_properties(ids, property_names);
                Ok(EncodedBody::encode(&(out,))?)
            }
            "GetProperty" => {
                let id = i32::decode(args)?;
                let name = String::decode(args)?;
                let val = self.get_property(id, name)?;
                Ok(EncodedBody::encode(&(val,))?)
            }
            "Event" => {
                let id = i32::decode(args)?;
                let event_id = String::decode(args)?;
                let _data = Value::decode(args)?;
                let _timestamp = u32::decode(args)?;
                self.clicked(id, &event_id);
                Ok(EncodedBody::empty())
            }
            "EventGroup" => {
                let events = Vec::<(i32, String, Value, u32)>::decode(args)?;
                for (id, event, _, _) in events {
                    self.clicked(id, &event);
                }
                Ok(EncodedBody::encode(&(Vec::<i32>::new(),))?)
            }
            "AboutToShow" => {
                let id = i32::decode(args)?;
                let changed = self.about_to_show(id);
                Ok(EncodedBody::encode(&(changed,))?)
            }
            "AboutToShowGroup" => {
                let ids = Vec::<i32>::decode(args)?;
                let (updates, errors) = self.about_to_show_group(ids);
                Ok(EncodedBody::encode(&(updates, errors))?)
            }
            _ => Err(MethodError::unknown_method(member)),
        }
    }
}

/// Applies `input` to the shared [`HostState`] and emits [`TrayEvent::HostChanged`] without
/// holding the model lock when the resolved `Option<bool>` changed.
#[doc(hidden)] pub fn apply_host_input(model: &Shared, on_event: &Handler, input: HostInput) {
    let changed = model.lock().unwrap_or_else(|e| e.into_inner()).host.apply(input);
    if let Some(shown) = changed {
        dispatch_event(on_event, TrayEvent::HostChanged(shown));
    }
}

/// Asks the watcher to show the item, named by this connection's unique name so the host finds it
/// at `/StatusNotifierItem`, then queries `IsStatusNotifierHostRegistered`. Returns
/// [`HostInput::WatcherAbsent`] when no watcher owns the name on the session bus.
#[doc(hidden)] pub fn get_host_registered(conn: &Connection, stop: &StopSignal) -> rune_dbus::Result<bool> {
    let val: Value = conn.call_with_options(
        Some(WATCHER), WATCHER_PATH, Some(PROPS_IFACE), "Get",
        &(WATCHER, "IsStatusNotifierHostRegistered"), RPC_TIMEOUT, Some(stop.wakeup.as_fd()), false,
    )?;
    val.as_bool().ok_or_else(|| rune_dbus::Error::Protocol("invalid IsStatusNotifierHostRegistered".into()))
}

#[doc(hidden)] pub fn register_and_probe(conn: &Connection, stop: &StopSignal) -> HostInput {
    let Some(name) = conn.unique_name().map(str::to_owned) else { return HostInput::WatcherAbsent };
    if stop.is_stopped() { return HostInput::WatcherAbsent; }
    match conn.call_with_options::<_, ()>(
        Some(WATCHER), WATCHER_PATH, Some(WATCHER), "RegisterStatusNotifierItem",
        &(name.as_str(),), RPC_TIMEOUT, Some(stop.wakeup.as_fd()), false,
    ) {
        Ok(()) => {}
        Err(err) if portal::is_unavailable(&err) => return HostInput::WatcherAbsent,
        Err(_) => {}
    }
    if stop.is_stopped() { return HostInput::WatcherAbsent; }
    match get_host_registered(conn, stop) {
        Ok(host_registered) => HostInput::WatcherQueried { host_registered },
        Err(err) if portal::is_unavailable(&err) => HostInput::WatcherAbsent,
        Err(_) => HostInput::WatcherQueried { host_registered: false },
    }
}

/// Re-queries `IsStatusNotifierHostRegistered` after `StatusNotifierHostUnregistered` so
/// multi-host sessions stay reported as shown while another host remains registered.
#[doc(hidden)] pub fn probe_after_unregister(conn: &Connection, stop: &StopSignal) -> HostInput {
    if stop.is_stopped() { return HostInput::HostUnregistered; }
    match get_host_registered(conn, stop) {
        Ok(host_registered) => HostInput::WatcherQueried { host_registered },
        Err(err) if portal::is_unavailable(&err) => HostInput::WatcherAbsent,
        Err(_) => HostInput::HostUnregistered,
    }
}

#[doc(hidden)] pub fn setup_tray(
    model: &Shared,
    on_event: &Handler,
) -> rune_dbus::Result<(Connection, SubscriptionId, SubscriptionId, SubscriptionId)> {
    let conn = Connection::session_timeout(RPC_TIMEOUT)?;
    conn.serve_at(ITEM_PATH, Item { model: model.clone(), on_event: on_event.clone() });
    conn.serve_at(MENU_PATH, Menu { model: model.clone(), on_event: on_event.clone() });
    let owners = conn.subscribe(
        MatchRule::signal()
            .sender(DBUS_NAME)
            .path(DBUS_PATH)
            .interface(DBUS_NAME)
            .member("NameOwnerChanged")
            .arg(0, WATCHER),
        RPC_TIMEOUT,
    )?;
    let host_registered = conn.subscribe(
        MatchRule::signal()
            .sender(WATCHER)
            .path(WATCHER_PATH)
            .interface(WATCHER)
            .member("StatusNotifierHostRegistered"),
        RPC_TIMEOUT,
    )?;
    let host_unregistered = conn.subscribe(
        MatchRule::signal()
            .sender(WATCHER)
            .path(WATCHER_PATH)
            .interface(WATCHER)
            .member("StatusNotifierHostUnregistered"),
        RPC_TIMEOUT,
    )?;
    Ok((conn, owners, host_registered, host_unregistered))
}

impl Native {
    #[doc(hidden)] pub fn new(spec: TraySpec, on_event: Handler) -> Result<Self, TrayError> {
        let pixmaps = pixmaps_from_icon(&spec.icon)?;
        let model = Arc::new(Mutex::new(Model {
            pixmaps,
            id: spec.id,
            title: spec.title,
            tooltip: spec.tooltip,
            icon_name: spec.icon_name,
            menu: DbusMenu::new(spec.menu),
            menu_on_primary_click: spec.menu_on_primary_click,
            token: None,
            host: HostState::Unknown,
        }));
        let shared = model.clone();
        let (commands, receiver) = wake_channel::<Command>().map_err(backend)?;
        let stop = Arc::new(StopSignal::new().map_err(backend)?);
        let worker_stop = Arc::clone(&stop);
        let (ready, result) = mpsc::sync_channel(1);
        let (done_tx, done_rx) = mpsc::sync_channel(1);
        let worker = std::thread::Builder::new()
            .name("rune-tray".into())
            .spawn(move || {
                let (conn, owners, host_registered, host_unregistered) =
                    match setup_tray(&model, &on_event) {
                        Ok(v) => {
                            worker_stop.attach_conn(&v.0);
                            ready.send(Ok(())).ok();
                            v
                        }
                        Err(e) => {
                            ready.send(Err(backend(e))).ok();
                            done_tx.send(()).ok();
                            return;
                        }
                    };
                let initial = register_and_probe(&conn, &worker_stop);
                if !worker_stop.is_stopped() { apply_host_input(&model, &on_event, initial); }
                'worker: while !worker_stop.is_stopped() {
                    receiver.clear_wakeup();
                    loop {
                        match receiver.try_recv() {
                            TryRecv::Item(Command::LayoutUpdated { item_is_menu_changed }) => {
                                let (revision, is_menu) = {
                                    let g = model.lock().unwrap_or_else(|e| e.into_inner());
                                    (g.menu.revision(), g.item_is_menu())
                                };
                                conn.emit_signal(None, MENU_PATH, MENU_IFACE, "LayoutUpdated", &(revision, ROOT)).ok();
                                if item_is_menu_changed {
                                    let changed = VarDict::from([("ItemIsMenu".to_owned(), Value::Bool(is_menu))]);
                                    conn.emit_properties_changed(ITEM_PATH, ITEM_IFACE, changed, &[]).ok();
                                }
                            }
                            TryRecv::Item(Command::NewToolTip) => { conn.emit_signal(None, ITEM_PATH, ITEM_IFACE, "NewToolTip", &()).ok(); }
                            TryRecv::Item(Command::NewIcon) => { conn.emit_signal(None, ITEM_PATH, ITEM_IFACE, "NewIcon", &()).ok(); }
                            TryRecv::Item(Command::NewTitle) => { conn.emit_signal(None, ITEM_PATH, ITEM_IFACE, "NewTitle", &()).ok(); }
                            TryRecv::Empty => break,
                            TryRecv::Closed => break 'worker,
                        }
                    }

                    let mut did_rpc = false;
                    while let Some(changed) = conn.try_next_signal(owners) {
                        if let Ok((name, _, new_owner)) = changed.decode_body::<(String, String, String)>()
                            && let Some(has_owner) = classify_watcher_owner_change(&name, &new_owner, WATCHER)
                        {
                            let input = if has_owner { did_rpc = true; register_and_probe(&conn, &worker_stop) } else { HostInput::WatcherAbsent };
                            if !worker_stop.is_stopped() { apply_host_input(&model, &on_event, input); }
                        }
                    }
                    while conn.try_next_signal(host_registered).is_some() {
                        if !worker_stop.is_stopped() { apply_host_input(&model, &on_event, HostInput::HostRegistered); }
                    }
                    while conn.try_next_signal(host_unregistered).is_some() {
                        did_rpc = true;
                        let input = probe_after_unregister(&conn, &worker_stop);
                        if !worker_stop.is_stopped() { apply_host_input(&model, &on_event, input); }
                    }
                    if did_rpc { continue; }

                    let mut sources = [
                        PollSource::read(conn.as_fd()),
                        PollSource::read(receiver.as_fd()),
                        PollSource::read(worker_stop.wakeup.as_fd()),
                    ];
                    if poll_until(&mut sources, None).is_err() || worker_stop.is_stopped() { break; }
                    if sources[0].is_readable() && conn.pump_incoming().is_err() { break; }
                }
                // Closing the connection removes the icon at once.
                conn.close();
                done_tx.send(()).ok();
            })
            .map_err(backend)?;
        match result.recv() {
            Ok(Ok(())) => {
                let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
                LIVE.lock().unwrap_or_else(|e| e.into_inner()).push((id, Arc::clone(&stop)));
                Ok(Self {
                    id,
                    model: shared,
                    commands: Some(commands),
                    stop: Some(stop),
                    done: Mutex::new(Some(done_rx)),
                    worker: Some(worker),
                })
            }
            Ok(Err(e)) => {
                worker.join().ok();
                Err(e)
            }
            Err(_) => {
                worker.join().ok();
                Err(backend("tray thread exited"))
            }
        }
    }

    #[doc(hidden)] pub fn send_signal(&self, signal: Option<Command>) {
        if let Some(signal) = signal
            && let Some(c) = &self.commands
        {
            c.try_send(signal).ok();
        }
    }

    #[doc(hidden)] pub fn set_menu(&self, menu: Vec<TrayItem>) {
        let signal = self.model.lock().unwrap_or_else(|e| e.into_inner()).set_menu(menu);
        self.send_signal(signal);
    }

    #[doc(hidden)] pub fn set_tooltip(&self, tooltip: String) {
        let signal = self.model.lock().unwrap_or_else(|e| e.into_inner()).set_tooltip(tooltip);
        self.send_signal(signal);
    }

    #[doc(hidden)] pub fn set_accessibility_label(&self, _label: String) {}

    #[doc(hidden)] pub fn set_icon(&self, icon: TrayIcon) -> Result<(), TrayError> {
        let pixmaps = pixmaps_from_icon(&icon)?;
        let signal = self.model.lock().unwrap_or_else(|e| e.into_inner()).set_pixmaps(pixmaps);
        self.send_signal(signal);
        Ok(())
    }

    #[doc(hidden)] pub fn set_icon_name(&self, name: String) {
        let signal = self.model.lock().unwrap_or_else(|e| e.into_inner()).set_icon_name(name);
        self.send_signal(signal);
    }

    #[doc(hidden)] pub fn set_title(&self, title: String) {
        let signal = self.model.lock().unwrap_or_else(|e| e.into_inner()).set_title(title);
        self.send_signal(signal);
    }

    #[doc(hidden)] pub fn rect(&self) -> Option<[i32; 4]> {
        None
    }

    #[doc(hidden)] pub fn host_shown(&self) -> Option<bool> {
        self.model.lock().unwrap_or_else(|e| e.into_inner()).host.host_shown()
    }
}

impl Drop for Native {
    fn drop(&mut self) {
        let removed = {
            let mut live = LIVE.lock().unwrap_or_else(|e| e.into_inner());
            live.iter()
                .position(|(id, _)| *id == self.id)
                .map(|pos| live.swap_remove(pos))
        };
        drop(removed);
        if let Some(stop) = self.stop.take() {
            stop.stop();
        }
        self.commands.take();
        // Join cleanly when the worker exits promptly; detach if a callback or socket is stalled
        // so UI teardown never blocks waiting on a remote watcher.
        let exited = self
            .done
            .get_mut()
            .unwrap_or_else(|e| e.into_inner())
            .take()
            .is_some_and(|rx| rx.recv_timeout(SHUTDOWN_JOIN_TIMEOUT).is_ok());
        if exited && let Some(worker) = self.worker.take() {
            worker.join().ok();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Native;

    #[test]
    fn native_is_send_and_sync() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<Native>();
    }
}
