//! StatusNotifierItem (`org.kde.StatusNotifierItem`) with a `com.canonical.dbusmenu` menu, on
//! its own session-bus connection and thread. The watcher is asked to show the item, again
//! whenever a new watcher takes the name (a bar that starts later or restarts).
use super::{DBUSMENU_ROOT as ROOT, DbusMenu, DbusMenuValue, Handler, TrayError, TrayEvent, TrayIcon, TrayItem, TraySpec};
use crate::platform::portal;
use async_channel::{Sender, unbounded};
use futures_lite::{FutureExt, StreamExt};
use std::{collections::HashMap, sync::{Arc, Mutex, atomic::{AtomicU64, Ordering}, mpsc}, thread::JoinHandle, time::Duration};
use zbus::{
    Connection, Proxy,
    object_server::SignalEmitter,
    zvariant::{OwnedObjectPath, OwnedValue, Str, Value},
};

const ITEM_PATH: &str = "/StatusNotifierItem";
const MENU_PATH: &str = "/MenuBar";
const WATCHER: &str = "org.kde.StatusNotifierWatcher";
const WATCHER_PATH: &str = "/StatusNotifierWatcher";
const RPC_TIMEOUT: Duration = Duration::from_secs(5);

type Pixmaps = Vec<(i32, i32, Vec<u8>)>;
/// One dbusmenu node, `(ia{sv}av)`; children are variants holding the same shape.
type Layout = (i32, HashMap<String, OwnedValue>, Vec<OwnedValue>);

struct Model {
    id: String,
    title: String,
    tooltip: String,
    icon_name: String,
    pixmaps: Pixmaps,
    menu: DbusMenu,
    menu_on_primary_click: bool,
    token: Option<String>,
}
impl Model {
    fn item_is_menu(&self) -> bool {
        super::primary_click_opens_menu(self.menu_on_primary_click, !self.menu.is_empty())
    }
}
type Shared = Arc<Mutex<Model>>;

enum Command {
    LayoutUpdated { item_is_menu_changed: bool },
    Tooltip(String),
    Icon(Pixmaps),
    IconName(String),
    Title(String),
}
/// Live tray command channels so exit (`tray::remove_all`) can close every StatusNotifierItem
/// D-Bus connection immediately before any warm-up drain wait, without waiting for `Tray::drop`.
static LIVE: Mutex<Vec<(u64, Sender<Command>)>> = Mutex::new(Vec::new());
static NEXT_ID: AtomicU64 = AtomicU64::new(1);

pub(super) fn remove_all() {
    let live = std::mem::take(&mut *LIVE.lock().unwrap_or_else(|e| e.into_inner()));
    for (_, tx) in live {
        tx.close();
    }
}

pub(super) struct Native { id: u64, model: Shared, commands: Option<Sender<Command>>, worker: Option<JoinHandle<()>> }

fn backend(e: impl std::fmt::Display) -> TrayError { TrayError::Backend(e.to_string()) }

fn dispatch_event(on_event: &Handler, event: TrayEvent) {
    if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| on_event(event))).is_err() {
        eprintln!("rune: tray callback panicked");
    }
}

/// ARGB32 in network byte order, as the spec's `IconPixmap` wants. Every non-empty bitmap on
/// `icon` is included so tray hosts can pick the closest resolution for their panel.
fn pixmaps_from_icon(icon: &TrayIcon) -> Result<Pixmaps, TrayError> {
    let mut pixmaps = Vec::with_capacity(icon.bitmap_count());
    for bitmap in icon.bitmaps() {
        if bitmap.width == 0 || bitmap.height == 0 {
            continue;
        }
        let width = i32::try_from(bitmap.width)
            .map_err(|_| TrayError::Backend("tray icon width overflow".into()))?;
        let height = i32::try_from(bitmap.height)
            .map_err(|_| TrayError::Backend("tray icon height overflow".into()))?;
        let argb = bitmap
            .rgba
            .as_chunks::<4>()
            .0
            .iter()
            .flat_map(|&[r, g, b, a]| [a, r, g, b])
            .collect();
        pixmaps.push((width, height, argb));
    }
    Ok(pixmaps)
}

fn properties(menu: &DbusMenu, id: i32) -> HashMap<String, OwnedValue> {
    menu.properties(id).into_iter().map(|(k, v)| (k.into(), match v {
        DbusMenuValue::StaticStr(s) => OwnedValue::from(Str::from_static(s)),
        DbusMenuValue::Str(s) => OwnedValue::from(Str::from(s)),
        DbusMenuValue::Bool(b) => OwnedValue::from(b),
        DbusMenuValue::Int(i) => OwnedValue::from(i),
    })).collect()
}
fn layout(menu: &DbusMenu, id: i32) -> Layout {
    let children = if id == ROOT {
        menu.ids().filter_map(|child| OwnedValue::try_from(Value::from(layout(menu, child))).ok()).collect()
    } else { Vec::new() };
    (id, properties(menu, id), children)
}

struct Item { model: Shared, on_event: Handler }

#[zbus::interface(name = "org.kde.StatusNotifierItem")]
impl Item {
    fn activate(&self, _x: i32, _y: i32) {
        let token = self.model.lock().unwrap_or_else(|e| e.into_inner()).token.take();
        dispatch_event(&self.on_event, TrayEvent::Activate { token });
    }
    fn secondary_activate(&self, _x: i32, _y: i32) {}
    /// The host draws the menu from `Menu`.
    fn context_menu(&self, _x: i32, _y: i32) {}
    fn scroll(&self, _delta: i32, _orientation: &str) {}
    fn provide_xdg_activation_token(&self, token: String) { self.model.lock().unwrap().token = Some(token); }
    #[zbus(property)]
    fn category(&self) -> &str { "ApplicationStatus" }
    #[zbus(property)]
    fn id(&self) -> String { self.model.lock().unwrap().id.clone() }
    #[zbus(property)]
    fn title(&self) -> String { self.model.lock().unwrap().title.clone() }
    #[zbus(property)]
    fn status(&self) -> &str { "Active" }
    #[zbus(property)]
    fn window_id(&self) -> i32 { 0 }
    /// A host that resolves the name draws that icon, and may recolour a symbolic one to fit its
    /// panel; one that can't, or gets no name, draws `IconPixmap`.
    #[zbus(property)]
    fn icon_name(&self) -> String { self.model.lock().unwrap().icon_name.clone() }
    #[zbus(property)]
    fn icon_pixmap(&self) -> Pixmaps { self.model.lock().unwrap().pixmaps.clone() }
    #[zbus(property)]
    fn tool_tip(&self) -> (String, Pixmaps, String, String) {
        (String::new(), Vec::new(), self.model.lock().unwrap().tooltip.clone(), String::new())
    }
    #[zbus(property)]
    fn item_is_menu(&self) -> bool { self.model.lock().unwrap_or_else(|e| e.into_inner()).item_is_menu() }
    #[zbus(property)]
    fn menu(&self) -> OwnedObjectPath { OwnedObjectPath::try_from(MENU_PATH).expect("MENU_PATH is an object path") }
    #[zbus(signal)]
    async fn new_icon(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;
    #[zbus(signal)]
    async fn new_title(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;
    #[zbus(signal)]
    async fn new_tool_tip(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;
}

struct Menu { model: Shared, on_event: Handler }
impl Menu {
    fn clicked(&self, id: i32, event: &str) {
        if event != "clicked" || id <= ROOT { return; }
        let Some(picked) = self.model.lock().unwrap_or_else(|e| e.into_inner()).menu.action_id(id).map(str::to_owned) else { return };
        dispatch_event(&self.on_event, TrayEvent::Menu(picked));
    }
    fn open_root(&self) -> bool {
        let before = self.model.lock().unwrap_or_else(|e| e.into_inner()).menu.revision();
        dispatch_event(&self.on_event, TrayEvent::MenuOpened);
        let after = self.model.lock().unwrap_or_else(|e| e.into_inner()).menu.revision();
        after != before
    }
}

#[zbus::interface(name = "com.canonical.dbusmenu")]
impl Menu {
    fn get_layout(&self, parent_id: i32, _recursion_depth: i32, _property_names: Vec<String>) -> (u32, Layout) {
        let model = self.model.lock().unwrap();
        (model.menu.revision(), layout(&model.menu, parent_id))
    }
    fn get_group_properties(&self, ids: Vec<i32>, _property_names: Vec<String>) -> Vec<(i32, HashMap<String, OwnedValue>)> {
        let model = self.model.lock().unwrap();
        // No ids asks for every item.
        let ids = if ids.is_empty() { model.menu.ids().collect() } else { ids };
        ids.into_iter().map(|id| (id, properties(&model.menu, id))).collect()
    }
    fn get_property(&self, id: i32, name: String) -> zbus::fdo::Result<OwnedValue> {
        properties(&self.model.lock().unwrap().menu, id).remove(&name)
            .ok_or_else(|| zbus::fdo::Error::InvalidArgs("no such menu property".into()))
    }
    fn event(&self, id: i32, event_id: String, _data: OwnedValue, _timestamp: u32) { self.clicked(id, &event_id); }
    fn event_group(&self, events: Vec<(i32, String, OwnedValue, u32)>) -> Vec<i32> {
        for (id, event, _, _) in events { self.clicked(id, &event); }
        Vec::new()
    }
    fn about_to_show(&self, id: i32) -> bool { id == ROOT && self.open_root() }
    fn about_to_show_group(&self, ids: Vec<i32>) -> (Vec<i32>, Vec<i32>) {
        if ids.contains(&ROOT) && self.open_root() {
            (vec![ROOT], Vec::new())
        } else {
            (Vec::new(), Vec::new())
        }
    }
    #[zbus(property)]
    fn version(&self) -> u32 { 3 }
    #[zbus(property)]
    fn text_direction(&self) -> &str { "ltr" }
    #[zbus(property)]
    fn status(&self) -> &str { "normal" }
    #[zbus(property)]
    fn icon_theme_path(&self) -> Vec<String> { Vec::new() }
    #[zbus(signal)]
    async fn layout_updated(emitter: &SignalEmitter<'_>, revision: u32, parent: i32) -> zbus::Result<()>;
}

/// Asks the watcher to show the item, named by this connection's unique name so the host
/// finds it at `/StatusNotifierItem`. No watcher means no tray host yet.
async fn register(conn: &Connection) {
    let Some(name) = conn.unique_name().map(|n| n.to_string()) else { return };
    let call = async {
        let watcher = Proxy::new(conn, WATCHER, WATCHER_PATH, WATCHER).await?;
        watcher.call::<_, _, ()>("RegisterStatusNotifierItem", &(name.as_str(),)).await
    };
    let _ = portal::timeout(RPC_TIMEOUT, call).await;
}

impl Native {
    pub(super) fn new(spec: TraySpec, on_event: Handler) -> Result<Self, TrayError> {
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
        }));
        let shared = model.clone();
        let (commands, receiver) = unbounded();
        let (ready, result) = mpsc::sync_channel(1);
        let worker = std::thread::Builder::new().name("rune-tray".into()).spawn(move || {
            async_io::block_on(async move {
                let setup = async {
                    let conn = zbus::connection::Builder::session()?
                        .serve_at(ITEM_PATH, Item { model: model.clone(), on_event: on_event.clone() })?
                        .serve_at(MENU_PATH, Menu { model: model.clone(), on_event })?
                        .build().await?;
                    let bus = Proxy::new(&conn, "org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus").await?;
                    let owners = bus.receive_signal_with_args("NameOwnerChanged", &[(0, WATCHER)]).await?;
                    Ok::<_, zbus::Error>((conn, owners))
                };
                let (conn, mut owners) = match portal::timeout(RPC_TIMEOUT, setup).await {
                    Some(Ok(v)) => { ready.send(Ok(())).ok(); v }
                    Some(Err(e)) => { ready.send(Err(backend(e))).ok(); return; }
                    None => { ready.send(Err(backend("session bus timed out"))).ok(); return; }
                };
                register(&conn).await;
                enum Wake {
                    Command(Option<Command>),
                    Owner(Option<zbus::Message>),
                }
                loop {
                    let next = async { Wake::Command(receiver.recv().await.ok()) }
                        .or(async { Wake::Owner(owners.next().await) })
                        .await;
                    match next {
                        Wake::Command(Some(Command::LayoutUpdated { item_is_menu_changed })) => {
                            let revision = model.lock().unwrap_or_else(|e| e.into_inner()).menu.revision();
                            if let Ok(emitter) = SignalEmitter::new(&conn, MENU_PATH) {
                                Menu::layout_updated(&emitter, revision, ROOT).await.ok();
                            }
                            if item_is_menu_changed
                                && let Ok(iface_ref) = conn.object_server().interface::<_, Item>(ITEM_PATH).await
                            {
                                iface_ref.get().await.item_is_menu_changed(iface_ref.signal_emitter()).await.ok();
                            }
                        }
                        Wake::Command(Some(Command::Tooltip(tooltip))) => {
                            model.lock().unwrap().tooltip = tooltip;
                            if let Ok(emitter) = SignalEmitter::new(&conn, ITEM_PATH) { Item::new_tool_tip(&emitter).await.ok(); }
                        }
                        Wake::Command(Some(Command::Icon(pixmaps))) => {
                            model.lock().unwrap().pixmaps = pixmaps;
                            if let Ok(emitter) = SignalEmitter::new(&conn, ITEM_PATH) { Item::new_icon(&emitter).await.ok(); }
                        }
                        Wake::Command(Some(Command::IconName(name))) => {
                            model.lock().unwrap().icon_name = name;
                            if let Ok(emitter) = SignalEmitter::new(&conn, ITEM_PATH) { Item::new_icon(&emitter).await.ok(); }
                        }
                        Wake::Command(Some(Command::Title(title))) => {
                            model.lock().unwrap().title = title;
                            if let Ok(emitter) = SignalEmitter::new(&conn, ITEM_PATH) { Item::new_title(&emitter).await.ok(); }
                        }
                        Wake::Command(None) | Wake::Owner(None) => break,
                        Wake::Owner(Some(changed)) => {
                            let owner = changed.body().deserialize::<(String, String, String)>().map(|(_, _, new)| new);
                            if owner.is_ok_and(|new| !new.is_empty()) { register(&conn).await; }
                        }
                    }
                }
                // Closing the connection removes the icon at once.
                conn.close().await.ok();
            });
        }).map_err(backend)?;
        match result.recv() {
            Ok(Ok(())) => {
                let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
                LIVE.lock().unwrap_or_else(|e| e.into_inner()).push((id, commands.clone()));
                Ok(Self { id, model: shared, commands: Some(commands), worker: Some(worker) })
            }
            Ok(Err(e)) => { worker.join().ok(); Err(e) }
            Err(_) => { worker.join().ok(); Err(backend("tray thread exited")) }
        }
    }
    pub(super) fn set_menu(&self, menu: Vec<TrayItem>) {
        let item_is_menu_changed = {
            let mut m = self.model.lock().unwrap_or_else(|e| e.into_inner());
            let was_menu = m.item_is_menu();
            m.menu.update(menu);
            was_menu != m.item_is_menu()
        };
        if let Some(c) = &self.commands {
            c.try_send(Command::LayoutUpdated { item_is_menu_changed }).ok();
        }
    }
    pub(super) fn set_tooltip(&self, tooltip: String) {
        if let Some(c) = &self.commands { c.try_send(Command::Tooltip(tooltip)).ok(); }
    }
    pub(super) fn set_accessibility_label(&self, _label: String) {}
    pub(super) fn set_icon(&self, icon: TrayIcon) -> Result<(), TrayError> {
        let pixmaps = pixmaps_from_icon(&icon)?;
        if let Some(c) = &self.commands { c.try_send(Command::Icon(pixmaps)).ok(); }
        Ok(())
    }
    pub(super) fn set_icon_name(&self, name: String) {
        if let Some(c) = &self.commands { c.try_send(Command::IconName(name)).ok(); }
    }
    pub(super) fn set_title(&self, title: String) {
        if let Some(c) = &self.commands { c.try_send(Command::Title(title)).ok(); }
    }
    pub(super) fn rect(&self) -> Option<[i32; 4]> { None }
}

impl Drop for Native {
    fn drop(&mut self) {
        LIVE.lock().unwrap_or_else(|e| e.into_inner()).retain(|(id, _)| *id != self.id);
        self.commands.take();
        if let Some(worker) = self.worker.take() { worker.join().ok(); }
    }
}

#[cfg(test)]
#[path = "sni_tests.rs"]
mod tests;
