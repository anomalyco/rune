//! Wayland global registry helper matching `wayland_client::globals`.

use core::any::Any;
use core::fmt;
use core::ops::RangeInclusive;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use super::backend::Backend;
use super::proto::all::wl_fixes::{self, WlFixes};
use super::proto::all::wl_registry::WlRegistry;
use super::queue::{Connection, EventQueue, QueueHandle};
use super::types::{
    Arg, Dispatch, DumbObjectData, InvalidId, ObjectData, Proxy, RawMessage, SendArg, WaylandError,
    to_cstring,
};

/// Single advertised Wayland global.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Global {
    pub name: u32,
    pub interface: String,
    pub version: u32,
}

/// Shared synchronized list of currently advertised globals (also attached as `WlRegistry`'s
/// `Dispatch` user data).
#[derive(Clone, Default)]
pub struct GlobalListContents {
    contents: Arc<Mutex<Vec<Global>>>,
}

impl GlobalListContents {
    /// Runs `f` with a shared slice of the current advertised globals.
    pub fn with_list<T>(&self, f: impl FnOnce(&[Global]) -> T) -> T {
        let guard = self
            .contents
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        f(&guard)
    }

    /// Returns a cloned snapshot of the current advertised globals.
    pub fn clone_list(&self) -> Vec<Global> {
        self.contents
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}

/// Error returned by [`registry_queue_init`].
#[derive(Debug)]
pub enum GlobalError {
    Backend(WaylandError),
    InvalidId(InvalidId),
}

impl From<WaylandError> for GlobalError {
    fn from(err: WaylandError) -> Self {
        Self::Backend(err)
    }
}

impl From<InvalidId> for GlobalError {
    fn from(err: InvalidId) -> Self {
        Self::InvalidId(err)
    }
}

impl fmt::Display for GlobalError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Backend(err) => err.fmt(f),
            Self::InvalidId(err) => err.fmt(f),
        }
    }
}

impl std::error::Error for GlobalError {}

/// Error returned by [`GlobalList::bind`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BindError {
    UnsupportedVersion {
        interface: &'static str,
        server_version: u32,
        required_version: u32,
    },
    NotPresent,
}

impl fmt::Display for BindError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedVersion {
                interface,
                server_version,
                required_version,
            } => write!(
                f,
                "global {interface} advertises version {server_version}, need >= {required_version}"
            ),
            Self::NotPresent => f.write_str("requested Wayland global is not present"),
        }
    }
}

impl std::error::Error for BindError {}

/// Live `wl_registry` wrapper keeping an updated list of advertised globals.
pub struct GlobalList {
    registry: WlRegistry,
    fixes: Arc<OnceLock<WlFixes>>,
}

impl GlobalList {
    /// Returns the shared [`GlobalListContents`].
    pub fn contents(&self) -> &GlobalListContents {
        self.registry
            .data::<GlobalListContents>()
            .expect("GlobalList registry carries GlobalListContents")
    }

    /// Returns a reference to the underlying `WlRegistry` proxy.
    #[inline]
    pub fn registry(&self) -> &WlRegistry {
        &self.registry
    }

    /// Binds the first advertised global matching `I::interface()` within `version`.
    pub fn bind<I, S, U>(
        &self,
        qh: &QueueHandle<S>,
        version: RangeInclusive<u32>,
        udata: U,
    ) -> Result<I, BindError>
    where
        I: Proxy + 'static,
        S: Dispatch<I, U> + 'static,
        U: Send + Sync + 'static,
    {
        let start = *version.start();
        let end = *version.end();
        let iface = I::interface();
        assert!(
            end <= iface.version,
            "requested max version {end} exceeds {} protocol max {}",
            iface.name,
            iface.version
        );
        let found = self.contents().with_list(|list| {
            list.iter()
                .find(|g| g.interface == iface.name)
                .map(|g| (g.name, g.version))
        });
        let Some((name, server_version)) = found else {
            return Err(BindError::NotPresent);
        };
        if server_version < start {
            return Err(BindError::UnsupportedVersion {
                interface: iface.name,
                server_version,
                required_version: start,
            });
        }
        Ok(self.registry.bind(name, server_version.min(end), qh, udata))
    }

    /// Destroys the registry using `wl_fixes.destroy_registry` when the compositor advertised
    /// `wl_fixes` (matching `wayland_client::globals::GlobalList::destroy`).
    pub fn destroy(self) {
        if let Some(fixes) = self.fixes.get() {
            let id = self.registry.id();
            fixes.destroy_registry(&self.registry);
            if let Some(backend) = fixes.backend().upgrade() {
                backend.destroy_object(&id).ok();
            }
            fixes.destroy();
        }
    }
}

struct RegistryState<S> {
    globals: GlobalListContents,
    handle: QueueHandle<S>,
    fixes: Arc<OnceLock<WlFixes>>,
    initial_roundtrip_done: AtomicBool,
}

impl<S> ObjectData for RegistryState<S>
where
    S: Dispatch<WlRegistry, GlobalListContents> + 'static,
{
    fn event(self: Arc<Self>, backend: &Backend, msg: RawMessage) -> Option<Arc<dyn ObjectData>> {
        let forward_msg = if self.initial_roundtrip_done.load(Ordering::Acquire) {
            Some(clone_registry_msg(&msg))
        } else {
            None
        };
        match msg.opcode {
            0 => {
                if let [Arg::Uint(name), Arg::Str(Some(interface)), Arg::Uint(version)] =
                    msg.args.as_slice()
                {
                    if interface == "wl_fixes" && *version >= 1 && self.fixes.get().is_none() {
                        let c_name = to_cstring(wl_fixes::WlFixes::interface().name.to_owned());
                        let fixes_data: Arc<dyn ObjectData> = Arc::new(DumbObjectData);
                        if let Ok(fid) = backend.send_request(
                            &msg.sender_id,
                            0,
                            &[
                                SendArg::Uint(*name),
                                SendArg::Str(Some(c_name)),
                                SendArg::Uint(1),
                                SendArg::NewId,
                            ],
                            Some(fixes_data.clone()),
                            Some((wl_fixes::WlFixes::interface(), 1)),
                        ) {
                            let fixes = WlFixes::from_inner(super::types::ProxyInner::new(
                                fid,
                                backend.downgrade(),
                                Some(fixes_data),
                            ));
                            self.fixes.set(fixes).ok();
                        }
                    }
                    self.globals
                        .contents
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .push(Global {
                            name: *name,
                            interface: interface.clone(),
                            version: *version,
                        });
                }
            }
            1 => {
                if let [Arg::Uint(remove)] = msg.args.as_slice() {
                    self.globals
                        .contents
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .retain(|g| g.name != *remove);
                }
            }
            _ => {}
        }
        if let Some(fwd) = forward_msg {
            if let Some(inner) = self.handle.upgrade_queue() {
                QueueHandle::<S>::enqueue_into::<WlRegistry, GlobalListContents>(&inner, fwd, self);
            }
        }
        None
    }

    fn data_as_any(&self) -> &dyn Any {
        &self.globals
    }
}

fn clone_registry_msg(msg: &RawMessage) -> RawMessage {
    let args = msg
        .args
        .iter()
        .map(|a| match a {
            Arg::Uint(u) => Arg::Uint(*u),
            Arg::Int(i) => Arg::Int(*i),
            Arg::Fixed(f) => Arg::Fixed(*f),
            Arg::Str(s) => Arg::Str(s.clone()),
            Arg::Array(v) => Arg::Array(v.clone()),
            Arg::Object(o) => Arg::Object(o.clone()),
            Arg::NewId(o) => Arg::NewId(o.clone()),
            Arg::Fd(_) => Arg::Uint(0),
        })
        .collect();
    RawMessage {
        sender_id: msg.sender_id.clone(),
        opcode: msg.opcode,
        args,
    }
}

/// Initializes a [`GlobalList`] and [`EventQueue<S>`] via an initial `wl_display.get_registry` +
/// roundtrip (without forwarding initial globals into `EventQueue`).
pub fn registry_queue_init<S>(conn: &Connection) -> Result<(GlobalList, EventQueue<S>), GlobalError>
where
    S: Dispatch<WlRegistry, GlobalListContents> + 'static,
{
    let queue = conn.new_event_queue::<S>();
    let fixes = Arc::new(OnceLock::new());
    let state = Arc::new(RegistryState {
        globals: GlobalListContents::default(),
        handle: queue.handle(),
        fixes: fixes.clone(),
        initial_roundtrip_done: AtomicBool::new(false),
    });
    let backend = conn.backend_ref();
    let display_id = backend.display_id();
    let reg_id = backend.send_request(
        &display_id,
        1,
        &[SendArg::NewId],
        Some(state.clone()),
        Some((WlRegistry::interface(), 1)),
    )?;
    let registry = WlRegistry::from_inner(super::types::ProxyInner::new(
        reg_id,
        backend.downgrade(),
        Some(state.clone()),
    ));
    conn.roundtrip()?;
    state.initial_roundtrip_done.store(true, Ordering::Release);
    Ok((GlobalList { registry, fixes }, queue))
}