//! Unit tests for `linux_wayland` static C ABI tables, argument marshaling, destructors,
//! `ObjectId` identity, `WEnum` / bitfields, and `raw_dispatcher` unwind safety.

#![allow(unsafe_code)]

use core::ffi::CStr;
use core::mem::{align_of, size_of};
use core::ptr;
use std::os::unix::net::UnixStream;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use super::backend::{Backend, ReadEventsGuard};
use super::dispatch::invoke_raw_dispatcher_for_test;
use super::ffi::{
    DUMMY_ZWP_TABLET_TOOL_V2_INTERFACE, TYPES_NULL, WL_MARSHAL_FLAG_DESTROY, WaylandLib,
    WlArgument, WlArray, WlInterface, WlMessage,
};
use super::proto::ALL_INTERFACES;
use super::protocol::wl_callback::{self, WlCallback};
use super::protocol::wl_data_device::{self, WlDataDevice};
use super::protocol::wl_data_device_manager::DndAction;
use super::protocol::wl_output::Transform;
use super::protocol::wl_registry::WlRegistry;
use super::protocol::wl_seat::Capability;
use super::protocol::wl_shm::Format;
use super::protocol::wl_surface::{self, WlSurface};
use super::types::{
    ANONYMOUS_INTERFACE, Arg, ArgType, DispatchError, ObjectData, ObjectId, ProtocolError, Proxy,
    RawMessage, WEnum, WaylandError,
};
use super::wp::cursor_shape::v1::client::wp_cursor_shape_manager_v1::WpCursorShapeManagerV1;
#[cfg(feature = "wayland")]
use super::ext::session_lock::v1::client::ext_session_lock_v1::ExtSessionLockV1;
#[cfg(feature = "wayland")]
use super::wlr::layer_shell::v1::client::zwlr_layer_shell_v1::ZwlrLayerShellV1;
#[cfg(feature = "wayland")]
use super::wp::presentation_time::client::wp_presentation_feedback::WpPresentationFeedback;
use super::xdg::shell::client::xdg_toplevel::XdgToplevel;
use super::{ConnectError, Connection, Dispatch, QueueHandle};

fn assert_send_sync<T: Send + Sync>() {}

#[test]
fn core_types_are_send_and_sync() {
    assert_send_sync::<Connection>();
    assert_send_sync::<Backend>();
    assert_send_sync::<ObjectId>();
    assert_send_sync::<WlSurface>();
    assert_send_sync::<XdgToplevel>();
    assert_send_sync::<QueueHandle<()>>();
    assert_send_sync::<ReadEventsGuard>();
}

#[test]
fn wl_argument_and_array_abi_layout() {
    assert_eq!(size_of::<WlArgument>(), size_of::<*const u8>());
    assert_eq!(align_of::<WlArgument>(), align_of::<*const u8>());
    assert_eq!(size_of::<WlArray>(), 3 * size_of::<usize>());
    assert_eq!(size_of::<WlMessage>(), 3 * size_of::<usize>());
    assert_eq!(WL_MARSHAL_FLAG_DESTROY, 1);
    assert!(TYPES_NULL.0.iter().all(|p| p.is_null()));

    // Verify fixed-point 24.8 round-trip encoding/decoding.
    for sample in [-123.5_f64, -1.0, 0.0, 0.25, 1.5, 4096.75] {
        let fixed = (sample * 256.0) as i32;
        let arg = WlArgument { f: fixed };
        // SAFETY: `arg` was just initialized with the `f` field.
        let decoded = unsafe { arg.f } as f64 / 256.0;
        assert!((decoded - sample).abs() < 1e-9, "sample={sample} decoded={decoded}");
    }
}

#[test]
fn all_static_wl_interface_tables_are_consistent() {
    #[cfg(all(feature = "wayland", feature = "kde-blur"))]
    assert_eq!(ALL_INTERFACES.len(), 110);
    #[cfg(all(feature = "wayland", not(feature = "kde-blur")))]
    assert_eq!(ALL_INTERFACES.len(), 108);
    #[cfg(not(feature = "wayland"))]
    assert_eq!(ALL_INTERFACES.len(), 38);
    for iface in ALL_INTERFACES {
        let c: &WlInterface = iface.c_ptr;
        assert!(!c.name.is_null(), "null name for {}", iface.name);
        // SAFETY: Generated interface names are static NUL-terminated C string literals.
        let c_name = unsafe { CStr::from_ptr(c.name) }.to_str().expect("valid UTF-8");
        assert_eq!(c_name, iface.name);
        assert_eq!(c.version as u32, iface.version);
        assert_eq!(c.method_count as usize, iface.requests.len());
        assert_eq!(c.event_count as usize, iface.events.len());

        validate_messages(c_name, iface.version, "request", c.methods, iface.requests);
        validate_messages(c_name, iface.version, "event", c.events, iface.events);
    }
}

fn validate_messages(
    iface_name: &str,
    iface_version: u32,
    kind: &str,
    c_ptr: *const WlMessage,
    descs: &[super::types::MessageDesc],
) {
    if descs.is_empty() {
        assert!(c_ptr.is_null(), "{iface_name} {kind}s pointer should be null when empty");
        return;
    }
    assert!(!c_ptr.is_null(), "{iface_name} {kind}s pointer must be non-null");
    for (idx, desc) in descs.iter().enumerate() {
        // SAFETY: `c_ptr` points to a static array of length `descs.len()`.
        let msg = unsafe { &*c_ptr.add(idx) };
        assert!(!msg.name.is_null());
        assert!(!msg.signature.is_null());
        assert!(!msg.types.is_null());
        // SAFETY: Generated message names and signatures are static C strings.
        let m_name = unsafe { CStr::from_ptr(msg.name) }.to_str().expect("UTF-8");
        // SAFETY: Generated signature is a static C string.
        let sig = unsafe { CStr::from_ptr(msg.signature) }.to_str().expect("UTF-8");
        assert_eq!(m_name, desc.name, "{iface_name}.{kind}[{idx}]");

        let mut chars = sig.bytes().peekable();
        let mut since_len = 0usize;
        while chars.peek().is_some_and(u8::is_ascii_digit) {
            chars.next();
            since_len += 1;
        }
        let expected_since =
            if since_len == 0 { 1 } else { sig[..since_len].parse::<u32>().expect("since") };
        assert_eq!(desc.since, expected_since, "{iface_name}.{m_name} since vs '{sig}'");
        assert!(
            (1..=iface_version).contains(&desc.since),
            "{iface_name}.{m_name} since {} outside 1..={iface_version}",
            desc.since
        );
        let mut wire_slots = 0usize;
        let mut obj_idx = 0usize;
        for arg in desc.signature {
            let nullable = match arg {
                ArgType::Str(n) | ArgType::Object(n) | ArgType::Array(n) => *n,
                _ => false,
            };
            if nullable {
                assert_eq!(
                    chars.next(),
                    Some(b'?'),
                    "{iface_name}.{m_name} missing '?' in '{sig}'"
                );
            }
            match arg {
                ArgType::Int => assert_eq!(chars.next(), Some(b'i')),
                ArgType::Uint => assert_eq!(chars.next(), Some(b'u')),
                ArgType::Fixed => assert_eq!(chars.next(), Some(b'f')),
                ArgType::Str(_) => assert_eq!(chars.next(), Some(b's')),
                ArgType::Array(_) => assert_eq!(chars.next(), Some(b'a')),
                ArgType::Fd => assert_eq!(chars.next(), Some(b'h')),
                ArgType::Object(_) => {
                    assert_eq!(chars.next(), Some(b'o'));
                    // SAFETY: `msg.types` has one slot per argument in `desc.signature`.
                    let t_ptr = unsafe { *msg.types.add(wire_slots) };
                    if let Some(expected_iface) = desc.arg_interfaces.get(obj_idx) {
                        assert!(ptr::eq(t_ptr, expected_iface.c_ptr));
                    } else {
                        assert!(t_ptr.is_null() || ptr::eq(t_ptr, &DUMMY_ZWP_TABLET_TOOL_V2_INTERFACE));
                    }
                    obj_idx += 1;
                }
                ArgType::NewId => {
                    if let Some(child_iface) = desc.child_interface {
                        assert_eq!(chars.next(), Some(b'n'));
                        // SAFETY: `msg.types` has a matching slot for the typed `new_id`.
                        let t_ptr = unsafe { *msg.types.add(wire_slots) };
                        assert!(!t_ptr.is_null(), "{iface_name}.{m_name} new_id slot is null");
                        assert!(ptr::eq(t_ptr, child_iface.c_ptr));
                    } else {
                        assert_eq!(chars.next(), Some(b's'));
                        assert_eq!(chars.next(), Some(b'u'));
                        assert_eq!(chars.next(), Some(b'n'));
                        wire_slots += 2;
                    }
                }
            }
            wire_slots += 1;
        }
        assert_eq!(chars.next(), None, "{iface_name}.{m_name} trailing bytes in '{sig}'");
    }
}

#[test]
fn opcodes_signatures_and_destructors_match_spec() {
    let reg = WlRegistry::interface();
    assert_eq!(reg.requests[0].name, "bind");
    // SAFETY: Static C signature for `wl_registry.bind`.
    let bind_sig = unsafe { CStr::from_ptr((*reg.c_ptr.methods).signature) }.to_str().unwrap();
    assert_eq!(bind_sig, "usun");
    assert!(reg.requests[0].child_interface.is_none());

    assert_eq!(reg.requests[0].since, 1);

    let surf = WlSurface::interface();
    assert_eq!(surf.requests[wl_surface::REQ_DESTROY_OPCODE as usize].name, "destroy");
    assert_eq!(surf.requests[wl_surface::REQ_DESTROY_OPCODE as usize].since, wl_surface::REQ_DESTROY_SINCE);
    assert!(surf.requests[wl_surface::REQ_DESTROY_OPCODE as usize].is_destructor);
    assert!(!surf.requests[wl_surface::REQ_COMMIT_OPCODE as usize].is_destructor);
    assert_eq!(surf.requests[wl_surface::REQ_SET_BUFFER_SCALE_OPCODE as usize].since, wl_surface::REQ_SET_BUFFER_SCALE_SINCE);
    assert_eq!(surf.requests[wl_surface::REQ_DAMAGE_BUFFER_OPCODE as usize].since, 4);
    assert_eq!(surf.requests[wl_surface::REQ_GET_RELEASE_OPCODE as usize].since, 7);
    assert_eq!(surf.events[wl_surface::EVT_PREFERRED_BUFFER_SCALE_OPCODE as usize].since, wl_surface::EVT_PREFERRED_BUFFER_SCALE_SINCE);
    assert_eq!(surf.events[wl_surface::EVT_PREFERRED_BUFFER_SCALE_OPCODE as usize].since, 6);

    let cb = WlCallback::interface();
    assert_eq!(cb.events[wl_callback::EVT_DONE_OPCODE as usize].name, "done");
    assert!(cb.events[wl_callback::EVT_DONE_OPCODE as usize].is_destructor);

    #[cfg(feature = "wayland")]
    {
        let fb = WpPresentationFeedback::interface();
        assert!(!fb.events[0].is_destructor);
        assert!(fb.events[1].is_destructor);
        assert!(fb.events[2].is_destructor);

        let lock = ExtSessionLockV1::interface();
        assert!(lock.requests.iter().any(|r| r.name == "unlock_and_destroy" && r.is_destructor));

        use super::wp::color_management::v1::client::{
            wp_image_description_creator_params_v1::{self, WpImageDescriptionCreatorParamsV1},
            wp_image_description_info_v1::{self, WpImageDescriptionInfoV1},
        };
        let creator = WpImageDescriptionCreatorParamsV1::interface();
        let create_req = &creator.requests[wp_image_description_creator_params_v1::REQ_CREATE_OPCODE as usize];
        assert_eq!(create_req.name, "create");
        assert!(create_req.is_destructor);
        let info = WpImageDescriptionInfoV1::interface();
        let done_evt = &info.events[wp_image_description_info_v1::EVT_DONE_OPCODE as usize];
        assert_eq!(done_evt.name, "done");
        assert!(done_evt.is_destructor);
    }

    let dd = WlDataDevice::interface();
    assert_eq!(dd.events[wl_data_device::EVT_DATA_OFFER_OPCODE as usize].name, "data_offer");
    assert_eq!(
        dd.events[wl_data_device::EVT_DATA_OFFER_OPCODE as usize]
            .child_interface
            .map(|i| i.name),
        Some("wl_data_offer")
    );

    // `wp_cursor_shape_manager_v1.get_tablet_tool_v2` uses the real `zwp_tablet_tool_v2`
    // descriptor under `wayland` and the dummy stub under `wayland-core` alone.
    let csm = WpCursorShapeManagerV1::interface();
    assert_eq!(csm.requests[2].name, "get_tablet_tool_v2");
    // SAFETY: Opcode 2 has signature `no`, slot 1 is `zwp_tablet_tool_v2`.
    let tool_ptr = unsafe { *(*csm.c_ptr.methods.add(2)).types.add(1) };
    #[cfg(not(feature = "wayland"))]
    assert!(ptr::eq(tool_ptr, &DUMMY_ZWP_TABLET_TOOL_V2_INTERFACE));
    #[cfg(feature = "wayland")]
    {
        use super::wp::tablet::zv2::client::{
            zwp_tablet_manager_v2::{self, ZwpTabletManagerV2},
            zwp_tablet_pad_group_v2::{self, ZwpTabletPadGroupV2},
            zwp_tablet_pad_v2::{self, ZwpTabletPadV2},
            zwp_tablet_seat_v2::{self, ZwpTabletSeatV2},
            zwp_tablet_tool_v2::{self, ZwpTabletToolV2},
        };
        assert!(ptr::eq(tool_ptr, ZwpTabletToolV2::interface().c_ptr));
        assert_eq!(csm.requests[2].arg_interfaces.len(), 1);
        let tm = ZwpTabletManagerV2::interface();
        assert!(tm.requests[zwp_tablet_manager_v2::REQ_DESTROY_OPCODE as usize].is_destructor);
        let ts = ZwpTabletSeatV2::interface();
        assert_eq!(ts.events[zwp_tablet_seat_v2::EVT_TABLET_ADDED_OPCODE as usize].child_interface.map(|i| i.name), Some("zwp_tablet_v2"));
        assert_eq!(ts.events[zwp_tablet_seat_v2::EVT_TOOL_ADDED_OPCODE as usize].child_interface.map(|i| i.name), Some("zwp_tablet_tool_v2"));
        assert_eq!(ts.events[zwp_tablet_seat_v2::EVT_PAD_ADDED_OPCODE as usize].child_interface.map(|i| i.name), Some("zwp_tablet_pad_v2"));
        let tt = ZwpTabletToolV2::interface();
        assert_eq!(tt.events[zwp_tablet_tool_v2::EVT_PROXIMITY_IN_OPCODE as usize].name, "proximity_in");
        assert_eq!(tt.events[zwp_tablet_tool_v2::EVT_FRAME_OPCODE as usize].name, "frame");
        assert!(tt.requests[zwp_tablet_tool_v2::REQ_DESTROY_OPCODE as usize].is_destructor);
        let pad = ZwpTabletPadV2::interface();
        assert_eq!(pad.events[zwp_tablet_pad_v2::EVT_GROUP_OPCODE as usize].child_interface.map(|i| i.name), Some("zwp_tablet_pad_group_v2"));
        let grp = ZwpTabletPadGroupV2::interface();
        assert_eq!(grp.events[zwp_tablet_pad_group_v2::EVT_RING_OPCODE as usize].child_interface.map(|i| i.name), Some("zwp_tablet_pad_ring_v2"));
        assert_eq!(grp.events[zwp_tablet_pad_group_v2::EVT_STRIP_OPCODE as usize].child_interface.map(|i| i.name), Some("zwp_tablet_pad_strip_v2"));
        assert_eq!(grp.events[zwp_tablet_pad_group_v2::EVT_DIAL_OPCODE as usize].child_interface.map(|i| i.name), Some("zwp_tablet_pad_dial_v2"));
    }

    #[cfg(feature = "wayland")]
    assert_eq!(ZwlrLayerShellV1::interface().name, "zwlr_layer_shell_v1");
}

#[test]
fn wenum_enums_and_bitflags_behave_correctly() {
    assert_eq!(WEnum::<Transform>::from(1), WEnum::Value(Transform::_90));
    assert_eq!(WEnum::<Transform>::from(999), WEnum::Unknown(999));
    let known_raw: u32 = WEnum::Value(Transform::_90).into();
    let unknown_raw: u32 = WEnum::<Transform>::from(999).into();
    assert_eq!(known_raw, 1);
    assert_eq!(unknown_raw, 999);
    assert_eq!(u32::from(Transform::Flipped270), 7);
    assert_eq!(Format::Argb8888 as u32, 0);
    assert_eq!(Format::Xrgb8888 as u32, 1);

    let mut caps = Capability::empty();
    assert!(caps.is_empty());
    caps.insert(Capability::Pointer | Capability::Keyboard);
    assert!(caps.contains(Capability::Pointer));
    assert!(!caps.contains(Capability::Touch));
    assert!(caps.intersects(Capability::Keyboard | Capability::Touch));
    caps.remove(Capability::Pointer);
    assert_eq!(caps, Capability::Keyboard);
    assert_eq!(Capability::from_bits(caps.bits()), Some(Capability::Keyboard));
    assert_eq!(Capability::from_bits(0x8000_0000), None);
    assert_eq!(WEnum::<Capability>::from(0x8000_0000), WEnum::Unknown(0x8000_0000));
    assert_eq!(u32::from(WEnum::Value(Capability::Keyboard)), Capability::Keyboard.bits());
    assert_eq!(u32::from(WEnum::<Capability>::from(0x8000_0000)), 0x8000_0000);
    assert_eq!(u32::from(DndAction::Copy | DndAction::Move), DndAction::Copy.bits() | DndAction::Move.bits());
}

#[test]
fn object_id_equality_and_error_formatting() {
    let a = ObjectId::null(&ANONYMOUS_INTERFACE);
    let b = ObjectId::null(&ANONYMOUS_INTERFACE);
    assert!(a.is_null());
    assert_eq!(a.protocol_id(), 0);
    assert!(a.as_ptr().is_null());
    assert_eq!(a, b);
    assert_eq!(a.to_string(), "<anonymous>@0");

    let alive = Arc::new(AtomicBool::new(true));
    let owned = ObjectId {
        id: 7,
        ptr: ptr::without_provenance_mut(0x1000),
        version: 4,
        alive: Some(alive.clone()),
        interface: WlSurface::interface(),
    };
    let same = owned.clone();
    assert_eq!(owned, same);
    assert_eq!(owned.as_ptr(), ptr::without_provenance_mut(0x1000));
    alive.store(false, Ordering::Release);
    assert!(owned.as_ptr().is_null());

    let proto_err = ProtocolError {
        code: 1,
        object_id: 7,
        object_interface: "wl_surface".into(),
        message: "invalid buffer".into(),
    };
    assert_eq!(
        proto_err.to_string(),
        "Protocol error 1 on object wl_surface@7: invalid buffer"
    );
    let empty_msg = ProtocolError {
        code: 1,
        object_id: 3,
        object_interface: "wl_surface".into(),
        message: String::new(),
    };
    assert_eq!(empty_msg.to_string(), "Protocol error 1 on object wl_surface@3");
    let err = WaylandError::Protocol(proto_err);
    assert!(err.clone().to_string().contains("wl_surface@7"));
    let disp = DispatchError::Backend(err);
    assert!(disp.to_string().contains("invalid buffer"));
}

#[test]
fn preload_matches_library_availability_across_threads() {
    let handle = std::thread::spawn(super::preload);
    let local = super::preload();
    let remote = handle.join().expect("preload thread panicked");
    assert_eq!(local, remote);
    assert_eq!(local, WaylandLib::get().is_some());

    let (client, _server) = UnixStream::pair().expect("unix socket pair");
    let conn = Connection::from_socket(client);
    if local {
        assert!(conn.is_ok());
    } else {
        assert_eq!(conn.err(), Some(ConnectError::NoWaylandLib));
    }
}

#[test]
fn raw_dispatcher_rejects_uninitialized_tls_without_unwinding() {
    let rc = invoke_raw_dispatcher_for_test(ptr::null_mut(), 0, ptr::null_mut());
    assert_eq!(rc, -1);
}

struct PanicData;
impl ObjectData for PanicData {
    fn event(self: Arc<Self>, _backend: &Backend, _msg: RawMessage) -> Option<Arc<dyn ObjectData>> {
        panic!("intentional dispatcher panic");
    }
    fn data_as_any(&self) -> &dyn core::any::Any {
        self
    }
}

#[test]
fn raw_dispatcher_catches_panic_across_ffi_boundary() {
    if WaylandLib::get().is_none() {
        return;
    }
    let Ok((client, mut server)) = UnixStream::pair() else {
        return;
    };
    let Ok(conn) = Connection::from_socket(client) else {
        return;
    };
    let display_id = conn.backend().display_id();
    let cb_id = conn
        .backend()
        .send_request(&display_id, 0, &[super::types::SendArg::NewId], Some(Arc::new(PanicData)), None)
        .expect("wl_display.sync");
    let pid = cb_id.protocol_id();
    conn.flush().expect("flush");
    // Send wl_callback.done(0) from the mock server so `raw_dispatcher` runs `PanicData::event`.
    use std::io::Write;
    let mut pkt = [0u8; 12];
    pkt[0..4].copy_from_slice(&pid.to_ne_bytes());
    pkt[4..8].copy_from_slice(&(12u32 << 16).to_ne_bytes());
    pkt[8..12].copy_from_slice(&99u32.to_ne_bytes());
    server.write_all(&pkt).expect("send done");
    if let Some(guard) = conn.prepare_read() {
        // `PanicData::event` panics; `raw_dispatcher` catches it and returns -1 (no abort/unwind).
        let res = super::queue::blocking_read(guard);
        assert!(res.is_err());
    }
    let _ = Arg::Uint(0);
}

#[derive(Default)]
struct SyncState(bool);
impl Dispatch<WlCallback, ()> for SyncState {
    fn event(
        state: &mut Self,
        _proxy: &WlCallback,
        event: wl_callback::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        let wl_callback::Event::Done { callback_data } = event;
        state.0 = callback_data == 42;
    }
}

#[test]
fn socket_roundtrip_dispatches_destructor_event() {
    if WaylandLib::get().is_none() {
        return;
    }
    let Ok((client, mut server)) = UnixStream::pair() else {
        return;
    };
    let Ok(conn) = Connection::from_socket(client) else {
        return;
    };
    let mut queue = conn.new_event_queue::<SyncState>();
    let cb = conn.display().sync(&queue.handle(), ());
    let cb_id = cb.id();
    let cb_weak = Arc::downgrade(cb.object_data().expect("cb object_data"));
    let pid = cb_id.protocol_id();
    drop(cb);
    conn.flush().expect("flush");

    let handle = std::thread::spawn(move || {
        use std::io::{Read, Write};
        let mut req = [0u8; 12];
        server.read_exact(&mut req).expect("read sync");
        let mut resp = [0u8; 12];
        resp[0..4].copy_from_slice(&pid.to_ne_bytes());
        resp[4..8].copy_from_slice(&(12u32 << 16).to_ne_bytes());
        resp[8..12].copy_from_slice(&42u32.to_ne_bytes());
        server.write_all(&resp).expect("write done");
    });

    let mut state = SyncState::default();
    if let Some(guard) = queue.prepare_read() {
        super::queue::blocking_read(guard).expect("read");
    }
    queue.dispatch_pending(&mut state).expect("dispatch");
    handle.join().expect("server");
    assert!(state.0);
    assert!(conn.object_info(cb_id).is_err(), "destructor event destroys proxy");
    assert!(cb_weak.upgrade().is_none(), "destructor event frees ObjectData after dispatch");
}
fn make_pipe() -> (std::os::fd::OwnedFd, std::os::fd::OwnedFd) {
    use std::os::fd::FromRawFd;
    let mut fds = [0i32; 2];
    // SAFETY: `fds` is a valid 2-int buffer for `libc::pipe`.
    assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
    // SAFETY: `pipe` succeeded and returned two owned file descriptors.
    unsafe { (std::os::fd::OwnedFd::from_raw_fd(fds[0]), std::os::fd::OwnedFd::from_raw_fd(fds[1])) }
}

#[test]
fn proxy_version_is_cached_without_dereferencing_c_proxy() {
    let alive = Arc::new(AtomicBool::new(true));
    let id = ObjectId {
        id: 12,
        // Non-dereferenceable sentinel proves `Proxy::version` never calls `wl_proxy_get_version`.
        ptr: ptr::without_provenance_mut(0x2000),
        version: 5,
        alive: Some(alive.clone()),
        interface: WlSurface::interface(),
    };
    if let Some((client, _server)) = UnixStream::pair().ok().filter(|_| WaylandLib::get().is_some())
        && let Ok(conn) = Connection::from_socket(client)
    {
        let surf = WlSurface::from_id(&conn, id.clone()).expect("from_id");
        assert_eq!(surf.version(), 5);
        assert_eq!(conn.object_info(id.clone()).expect("info").version, 5);
        alive.store(false, Ordering::Release);
        assert_eq!(surf.version(), 0);
        assert!(conn.object_info(id).is_err());
    }
}

#[test]
fn cross_backend_proxy_lookup_tracks_owner_lifetime() {
    if WaylandLib::get().is_none() {
        return;
    }
    let Ok((client, _server)) = UnixStream::pair() else {
        return;
    };
    let Ok(host) = Connection::from_socket(client) else {
        return;
    };
    // SAFETY: `host` owns the live `wl_display` and outlives `guest`.
    let guest = Connection::from_backend(unsafe {
        Backend::from_foreign_display(host.backend().display_ptr())
    });
    let qh = host.new_event_queue::<SyncState>();
    let cb = host.display().sync(&qh.handle(), ());
    let raw_ptr = cb.id().as_ptr();
    assert!(!raw_ptr.is_null());

    // SAFETY: `cb` is live and not concurrently destroyed here.
    let guest_id = unsafe { ObjectId::from_ptr(WlCallback::interface(), raw_ptr) }
        .expect("guest resolves Rune-managed proxy");
    assert_eq!(guest_id, cb.id());
    assert!(super::dispatch::lookup_live_proxy(raw_ptr).is_some());
    assert!(guest.object_info(guest_id.clone()).is_ok());

    host.backend().destroy_object(&cb.id()).expect("destroy on host");
    assert!(!cb.is_alive());
    assert!(guest_id.as_ptr().is_null(), "guest observes host destruction");
    assert!(guest.object_info(guest_id).is_err());
    assert!(super::dispatch::lookup_live_proxy(raw_ptr).is_none());
    drop(guest);
    drop(qh);
    drop(host);
}

#[test]
fn from_inner_and_marshal_validation_reject_mismatches() {
    if WaylandLib::get().is_none() {
        return;
    }
    let Ok((client, _server)) = UnixStream::pair() else {
        return;
    };
    let Ok(conn) = Connection::from_socket(client) else {
        return;
    };
    let surf_id = ObjectId {
        id: 9,
        ptr: ptr::without_provenance_mut(0x3000),
        version: 4,
        alive: Some(Arc::new(AtomicBool::new(true))),
        interface: WlSurface::interface(),
    };
    let surf = WlSurface::from_id(&conn, surf_id).expect("surface");
    let mismatched = XdgToplevel::from_inner(surf.inner().clone());
    assert!(!mismatched.is_alive());
    assert!(mismatched.id().is_null());
    assert_eq!(mismatched.id().interface().name, "xdg_toplevel");

    let mut c_args = [WlArgument { u: 0 }; super::marshal::MAX_SEND_ARGS];
    let mut c_arrays = [WlArray {
        size: 0,
        alloc: 0,
        data: ptr::null_mut(),
    }; super::marshal::MAX_SEND_ARRAYS];
    let bind_desc = &WlRegistry::interface().requests[0];
    let ok_bind = [
        super::types::SendArg::Uint(1),
        super::types::SendArg::Str(Some(super::types::to_cstring("wl_compositor".into()))),
        super::types::SendArg::Uint(4),
        super::types::SendArg::NewId,
    ];
    assert!(super::marshal::pack_and_validate_args(bind_desc, &ok_bind, &mut c_args, &mut c_arrays).is_ok());
    // Wrong arity and wrong tag are rejected.
    assert!(super::marshal::pack_and_validate_args(bind_desc, &ok_bind[..2], &mut c_args, &mut c_arrays).is_err());
    assert!(super::marshal::pack_and_validate_args(bind_desc, &[super::types::SendArg::Int(1)], &mut c_args, &mut c_arrays).is_err());

    // `wl_surface.attach(?oii)` accepts None buffer and rejects mismatched object interface.
    let attach_desc = &WlSurface::interface().requests[wl_surface::REQ_ATTACH_OPCODE as usize];
    assert!(super::marshal::pack_and_validate_args(
        attach_desc,
        &[super::types::SendArg::Object(None), super::types::SendArg::Int(0), super::types::SendArg::Int(0)],
        &mut c_args,
        &mut c_arrays,
    ).is_ok());
    assert!(super::marshal::pack_and_validate_args(
        attach_desc,
        &[super::types::SendArg::Object(Some(&surf.id())), super::types::SendArg::Int(0), super::types::SendArg::Int(0)],
        &mut c_args,
        &mut c_arrays,
    ).is_err());
}

#[test]
fn null_object_event_arg_yields_inert_proxy_and_nullable_yields_none() {
    use super::protocol::{wl_data_offer::WlDataOffer, wl_keyboard, wl_pointer};
    if WaylandLib::get().is_none() {
        return;
    }
    let Ok((client, _server)) = UnixStream::pair() else {
        return;
    };
    let Ok(conn) = Connection::from_socket(client) else {
        return;
    };
    let ptr_msg = RawMessage {
        sender_id: ObjectId::null(wl_pointer::WlPointer::interface()),
        opcode: wl_pointer::EVT_LEAVE_OPCODE,
        args: [Arg::Uint(7), Arg::Object(ObjectId::null(WlSurface::interface()))].into(),
    };
    let (_, ptr_ev) = wl_pointer::WlPointer::parse_event(&conn, ptr_msg, None).expect("pointer leave");
    match ptr_ev {
        wl_pointer::Event::Leave { serial, surface } => {
            assert_eq!(serial, 7);
            assert!(!surface.is_alive());
            assert!(surface.id().is_null());
            assert_eq!(surface.id().protocol_id(), 0);
            assert_eq!(surface.version(), 0);
        }
        other => panic!("unexpected pointer event: {other:?}"),
    }

    let kbd_msg = RawMessage {
        sender_id: ObjectId::null(wl_keyboard::WlKeyboard::interface()),
        opcode: wl_keyboard::EVT_LEAVE_OPCODE,
        args: [Arg::Uint(8), Arg::Object(ObjectId::null(WlSurface::interface()))].into(),
    };
    let (_, kbd_ev) = wl_keyboard::WlKeyboard::parse_event(&conn, kbd_msg, None).expect("keyboard leave");
    assert!(matches!(kbd_ev, wl_keyboard::Event::Leave { serial: 8, ref surface } if surface.id().is_null()));

    let sel_msg = RawMessage {
        sender_id: ObjectId::null(WlDataDevice::interface()),
        opcode: wl_data_device::EVT_SELECTION_OPCODE,
        args: [Arg::Object(ObjectId::null(WlDataOffer::interface()))].into(),
    };
    let (_, sel_ev) = WlDataDevice::parse_event(&conn, sel_msg, None).expect("selection");
    assert!(matches!(sel_ev, wl_data_device::Event::Selection { id: None }));
}

#[test]
fn event_queue_drop_breaks_cycle_and_releases_pending_fds() {
    use std::os::fd::AsRawFd;
    if WaylandLib::get().is_none() {
        return;
    }
    let Ok((client, _server)) = UnixStream::pair() else {
        return;
    };
    let Ok(conn) = Connection::from_socket(client) else {
        return;
    };
    let queue = conn.new_event_queue::<SyncState>();
    let qh = queue.handle();
    let odata = qh.make_data::<WlCallback, ()>(());
    let weak = Arc::downgrade(&odata);
    let (r1, w1) = make_pipe();
    qh.enqueue_event::<WlCallback, ()>(
        RawMessage {
            sender_id: ObjectId::null(WlCallback::interface()),
            opcode: 0,
            args: [Arg::Fd(w1)].into(),
        },
        odata,
    );
    assert!(weak.upgrade().is_some());
    drop(queue);
    assert!(weak.upgrade().is_none(), "QueueInner must not keep ObjectData alive after drop");
    let mut byte = [0u8; 1];
    // SAFETY: `r1` is a valid pipe read end; write end closed implies immediate EOF (0).
    assert_eq!(unsafe { libc::read(r1.as_raw_fd(), byte.as_mut_ptr().cast(), 1) }, 0);

    // Enqueueing via a surviving QueueHandle after EventQueue drop discards payloads immediately.
    let (r2, w2) = make_pipe();
    let odata2 = qh.make_data::<WlCallback, ()>(());
    qh.enqueue_event::<WlCallback, ()>(
        RawMessage {
            sender_id: ObjectId::null(WlCallback::interface()),
            opcode: 0,
            args: [Arg::Fd(w2)].into(),
        },
        odata2,
    );
    // SAFETY: `r2` is a valid pipe read end; discarded `w2` yields immediate EOF (0).
    assert_eq!(unsafe { libc::read(r2.as_raw_fd(), byte.as_mut_ptr().cast(), 1) }, 0);
}

#[test]
fn install_child_data_and_destroy_if_known_reject_stale_proxy_reuse() {
    struct TagData(u32);

    impl ObjectData for TagData {
        fn event(self: Arc<Self>, _: &Backend, _: RawMessage) -> Option<Arc<dyn ObjectData>> {
            None
        }

        fn data_as_any(&self) -> &dyn core::any::Any {
            self
        }
    }

    if WaylandLib::get().is_none() {
        return;
    }
    let Ok((client, _server)) = UnixStream::pair() else {
        return;
    };
    let Ok(conn) = Connection::from_socket(client) else {
        return;
    };
    let backend = conn.backend();
    let display_id = backend.display_id();
    let cb_id = backend
        .send_request(
            &display_id,
            0,
            &[super::types::SendArg::NewId],
            Some(Arc::new(TagData(1))),
            None,
        )
        .expect("wl_display.sync");
    let tag_of = |data: &Arc<dyn ObjectData>| {
        data.data_as_any().downcast_ref::<TagData>().map(|t| t.0)
    };

    // Dead liveness flag must prevent dereferencing `child_udata` even when `cb_id.ptr` is known.
    let dead_alive = AtomicBool::new(false);
    // SAFETY: `dead_alive` is false, so `install_child_data` must return without dereferencing.
    unsafe {
        backend.install_child_data(cb_id.ptr, ptr::null_mut(), &dead_alive, Arc::new(TagData(2)));
    }
    assert_eq!(tag_of(&backend.get_data(&cb_id).expect("live data")), Some(1));

    // Mismatched `ProxyUserData` must be rejected even when `child_alive` is true.
    let mut other_udata = super::backend::ProxyUserData {
        alive: Arc::new(AtomicBool::new(true)),
        data: Arc::new(TagData(9)),
        interface: WlCallback::interface(),
        version: 1,
    };
    let other_alive = AtomicBool::new(true);
    // SAFETY: `other_udata` is valid and distinct from `cb_id`'s attached `ProxyUserData`.
    unsafe {
        backend.install_child_data(cb_id.ptr, &mut other_udata, &other_alive, Arc::new(TagData(3)));
    }
    assert_eq!(tag_of(&other_udata.data), Some(9));
    assert_eq!(tag_of(&backend.get_data(&cb_id).expect("live data")), Some(1));

    // A stale `ObjectId` reusing the same `wl_proxy*` address must not destroy the live proxy.
    let stale_id = ObjectId {
        id: cb_id.id,
        ptr: cb_id.ptr,
        version: cb_id.version,
        alive: Some(Arc::new(AtomicBool::new(false))),
        interface: cb_id.interface,
    };
    backend.destroy_if_known(cb_id.ptr, &stale_id);
    assert!(cb_id.is_alive());
    assert_eq!(tag_of(&backend.get_data(&cb_id).expect("still live")), Some(1));

    // Matching live `child_alive` and `ProxyUserData` updates the proxy's handler.
    // SAFETY: `cb_id.ptr` is a live proxy owned by `backend` on this thread.
    let real_udata = unsafe { (backend.lib().wl_proxy_get_user_data)(cb_id.ptr) }
        .cast::<super::backend::ProxyUserData>();
    assert!(!real_udata.is_null());
    let live = cb_id.alive.as_ref().expect("alive flag");
    // SAFETY: `real_udata` is the `ProxyUserData` attached to `cb_id.ptr` with `live`.
    unsafe {
        backend.install_child_data(cb_id.ptr, real_udata, live, Arc::new(TagData(4)));
    }
    assert_eq!(tag_of(&backend.get_data(&cb_id).expect("updated data")), Some(4));
}

#[test]
fn owned_display_alive_flag_clears_on_disconnect() {
    if WaylandLib::get().is_none() {
        return;
    }
    let Ok((client, _server)) = UnixStream::pair() else {
        return;
    };
    let Ok(conn) = Connection::from_socket(client) else {
        return;
    };
    let disp = conn.display();
    let disp_id = disp.id();
    assert!(disp.is_alive());
    assert!(!disp_id.as_ptr().is_null());
    assert_eq!(disp.version(), 1);
    drop(conn);
    assert!(!disp.is_alive());
    assert!(disp_id.as_ptr().is_null());
    assert_eq!(disp.version(), 0);
}

#[test]
fn dispatch_pending_drains_queued_events_and_propagates_inner_error() {
    use std::io::Write;
    if WaylandLib::get().is_none() {
        return;
    }
    let Ok((client, mut server)) = UnixStream::pair() else {
        return;
    };
    let Ok(conn) = Connection::from_socket(client) else {
        return;
    };
    let display_id = conn.backend().display_id();
    let cb_id = conn
        .backend()
        .send_request(
            &display_id,
            0,
            &[super::types::SendArg::NewId],
            Some(Arc::new(PanicData)),
            None,
        )
        .expect("wl_display.sync");
    let pid = cb_id.protocol_id();
    conn.flush().expect("flush");
    let mut pkt = [0u8; 12];
    pkt[0..4].copy_from_slice(&pid.to_ne_bytes());
    pkt[4..8].copy_from_slice(&(12u32 << 16).to_ne_bytes());
    pkt[8..12].copy_from_slice(&7u32.to_ne_bytes());
    server.write_all(&pkt).expect("send done");
    conn.prepare_read()
        .expect("prepare_read")
        .read_without_dispatch()
        .expect("read_without_dispatch");

    let mut queue = conn.new_event_queue::<SyncState>();
    let qh = queue.handle();
    let odata = qh.make_data::<WlCallback, ()>(());
    qh.enqueue_event::<WlCallback, ()>(
        RawMessage {
            sender_id: ObjectId::null(WlCallback::interface()),
            opcode: wl_callback::EVT_DONE_OPCODE,
            args: [Arg::Uint(42)].into(),
        },
        odata,
    );
    let mut state = SyncState::default();
    let res = queue.dispatch_pending(&mut state);
    assert!(state.0, "already-queued event must be drained before returning error");
    assert!(matches!(res, Err(DispatchError::Backend(_))));
}

struct RecordingData(Arc<AtomicBool>);
impl ObjectData for RecordingData {
    fn event(self: Arc<Self>, _backend: &Backend, _msg: RawMessage) -> Option<Arc<dyn ObjectData>> {
        self.0.store(true, Ordering::SeqCst);
        None
    }
    fn data_as_any(&self) -> &dyn core::any::Any {
        self
    }
}

#[test]
fn raw_dispatcher_rejects_negative_fd_without_panicking_or_dispatching() {
    use std::os::fd::{AsRawFd, IntoRawFd};

    use super::dispatch::with_active_backend;
    use super::protocol::{wl_display, wl_keyboard, wl_registry, wl_seat};
    use super::types::{DumbObjectData, SendArg, to_cstring};

    if WaylandLib::get().is_none() {
        return;
    }
    let Ok((client, _server)) = UnixStream::pair() else {
        return;
    };
    let Ok(conn) = Connection::from_socket(client) else {
        return;
    };
    let backend = conn.backend();
    let display_id = backend.display_id();
    let reg_id = backend
        .send_request(
            &display_id,
            wl_display::REQ_GET_REGISTRY_OPCODE,
            &[SendArg::NewId],
            Some(Arc::new(DumbObjectData)),
            None,
        )
        .expect("wl_display.get_registry");
    let seat_id = backend
        .send_request(
            &reg_id,
            wl_registry::REQ_BIND_OPCODE,
            &[
                SendArg::Uint(1),
                SendArg::Str(Some(to_cstring("wl_seat".into()))),
                SendArg::Uint(1),
                SendArg::NewId,
            ],
            Some(Arc::new(DumbObjectData)),
            Some((wl_seat::WlSeat::interface(), 1)),
        )
        .expect("wl_registry.bind wl_seat");
    let called = Arc::new(AtomicBool::new(false));
    let kbd_id = backend
        .send_request(
            &seat_id,
            wl_seat::REQ_GET_KEYBOARD_OPCODE,
            &[SendArg::NewId],
            Some(Arc::new(RecordingData(called.clone()))),
            None,
        )
        .expect("wl_seat.get_keyboard");

    for bad_fd in [-1i32, -42i32] {
        let mut args = [WlArgument { u: 1 }, WlArgument { h: bad_fd }, WlArgument { u: 64 }];
        let (rc, panicked) = with_active_backend(&backend, || {
            invoke_raw_dispatcher_for_test(
                kbd_id.as_ptr().cast(),
                u32::from(wl_keyboard::EVT_KEYMAP_OPCODE),
                args.as_mut_ptr(),
            )
        });
        assert_eq!(rc, -1, "negative fd {bad_fd} must be rejected");
        assert!(!panicked, "negative fd {bad_fd} must not panic or unwind");
        assert!(!called.load(Ordering::SeqCst), "event callback must not run for fd {bad_fd}");
    }

    // Positive control: a valid FD is accepted, delivered, and closed when dropped.
    let (read_end, write_end) = make_pipe();
    let mut ok_args = [
        WlArgument { u: 1 },
        WlArgument { h: write_end.into_raw_fd() },
        WlArgument { u: 64 },
    ];
    let (rc, panicked) = with_active_backend(&backend, || {
        invoke_raw_dispatcher_for_test(
            kbd_id.as_ptr().cast(),
            u32::from(wl_keyboard::EVT_KEYMAP_OPCODE),
            ok_args.as_mut_ptr(),
        )
    });
    assert_eq!(rc, 0);
    assert!(!panicked);
    assert!(called.load(Ordering::SeqCst));
    let mut byte = [0u8; 1];
    // SAFETY: `read_end` is a valid pipe read end; `RecordingData::event` dropped the received write end.
    assert_eq!(unsafe { libc::read(read_end.as_raw_fd(), byte.as_mut_ptr().cast(), 1) }, 0);
}

#[test]
fn close_remaining_fds_closes_valid_trailing_fds_and_skips_negative() {
    use std::os::fd::{AsRawFd, IntoRawFd};

    let (read_end, write_end) = make_pipe();
    let sig = [ArgType::Fd, ArgType::Uint, ArgType::Fd];
    let args = [
        WlArgument { h: -1 },
        WlArgument { u: 7 },
        WlArgument { h: write_end.into_raw_fd() },
    ];
    // SAFETY: `args` has `sig.len()` entries matching `sig`, and owns `write_end`.
    unsafe { super::dispatch::close_remaining_fds(&sig, args.as_ptr()) };

    let mut byte = [0u8; 1];
    // SAFETY: `read_end` is a valid pipe read end; closing `write_end` yields immediate EOF (0).
    assert_eq!(unsafe { libc::read(read_end.as_raw_fd(), byte.as_mut_ptr().cast(), 1) }, 0);
}