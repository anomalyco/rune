//! Shared `ext_data_control_v1` / `zwlr_data_control_v1` protocol wrappers, dispatch macro,
//! seat binding, and `poll(2)` loop step used by both the Wayland clipboard worker
//! (`wayland::wire`) and the background change watcher (`watch::linux`).

use std::os::fd::{AsRawFd, BorrowedFd, OwnedFd};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use wayland_client::globals::GlobalList;
use wayland_client::protocol::wl_callback::WlCallback;
use wayland_client::protocol::wl_seat::WlSeat;
use wayland_client::{Connection, Dispatch, EventQueue, Proxy, QueueHandle};
use wayland_protocols::ext::data_control::v1::client::{
    ext_data_control_device_v1::ExtDataControlDeviceV1,
    ext_data_control_manager_v1::ExtDataControlManagerV1,
    ext_data_control_offer_v1::ExtDataControlOfferV1,
    ext_data_control_source_v1::ExtDataControlSourceV1,
};
use wayland_protocols_wlr::data_control::v1::client::{
    zwlr_data_control_device_v1::ZwlrDataControlDeviceV1,
    zwlr_data_control_manager_v1::ZwlrDataControlManagerV1,
    zwlr_data_control_offer_v1::ZwlrDataControlOfferV1,
    zwlr_data_control_source_v1::ZwlrDataControlSourceV1,
};

use super::super::offer::SelectionKind;
use crate::pipe::unix::StopSignal;

macro_rules! dual_proxy {
    ($(#[$meta:meta])* $name:ident($ext:ty, $zwlr:ty)) => {
        $(#[$meta])*
        pub(in crate::clipboard) enum $name {
            Ext($ext),
            Zwlr($zwlr),
        }

        impl $name {
            pub(in crate::clipboard) fn destroy(&self) {
                match self {
                    Self::Ext(p) => p.destroy(),
                    Self::Zwlr(p) => p.destroy(),
                }
            }
        }
    };
}

dual_proxy!(
    #[derive(Clone)]
    DataControlManager(ExtDataControlManagerV1, ZwlrDataControlManagerV1)
);
dual_proxy!(DataControlDevice(
    ExtDataControlDeviceV1,
    ZwlrDataControlDeviceV1
));
dual_proxy!(DataControlSource(
    ExtDataControlSourceV1,
    ZwlrDataControlSourceV1
));
dual_proxy!(DataControlOffer(
    ExtDataControlOfferV1,
    ZwlrDataControlOfferV1
));

impl DataControlManager {
    /// Binds `ext_data_control_manager_v1` (v1) if advertised, falling back to
    /// `zwlr_data_control_manager_v1` (v1..=2).
    pub(in crate::clipboard) fn bind<D>(globals: &GlobalList, qh: &QueueHandle<D>) -> Option<Self>
    where
        D: Dispatch<ExtDataControlManagerV1, ()> + Dispatch<ZwlrDataControlManagerV1, ()> + 'static,
    {
        globals
            .bind::<ExtDataControlManagerV1, _, _>(qh, 1..=1, ())
            .map(Self::Ext)
            .or_else(|_| {
                globals
                    .bind::<ZwlrDataControlManagerV1, _, _>(qh, 1..=2, ())
                    .map(Self::Zwlr)
            })
            .ok()
    }

    pub(in crate::clipboard) fn get_device<D>(
        &self,
        seat: &WlSeat,
        qh: &QueueHandle<D>,
        seat_id: u32,
    ) -> DataControlDevice
    where
        D: Dispatch<ExtDataControlDeviceV1, u32> + Dispatch<ZwlrDataControlDeviceV1, u32> + 'static,
    {
        match self {
            Self::Ext(m) => DataControlDevice::Ext(m.get_data_device(seat, qh, seat_id)),
            Self::Zwlr(m) => DataControlDevice::Zwlr(m.get_data_device(seat, qh, seat_id)),
        }
    }

    pub(in crate::clipboard) fn create_source<D>(
        &self,
        qh: &QueueHandle<D>,
        source_id: u64,
    ) -> DataControlSource
    where
        D: Dispatch<ExtDataControlSourceV1, u64> + Dispatch<ZwlrDataControlSourceV1, u64> + 'static,
    {
        match self {
            Self::Ext(m) => DataControlSource::Ext(m.create_data_source(qh, source_id)),
            Self::Zwlr(m) => DataControlSource::Zwlr(m.create_data_source(qh, source_id)),
        }
    }
}

impl DataControlDevice {
    pub(in crate::clipboard) fn supports_primary_selection(&self) -> bool {
        match self {
            Self::Ext(_) => true,
            Self::Zwlr(d) => d.version() >= 2,
        }
    }

    pub(in crate::clipboard) fn set_selection(&self, source: Option<&DataControlSource>) {
        match (self, source) {
            (Self::Ext(d), Some(DataControlSource::Ext(s))) => d.set_selection(Some(s)),
            (Self::Ext(d), None) => d.set_selection(None),
            (Self::Zwlr(d), Some(DataControlSource::Zwlr(s))) => d.set_selection(Some(s)),
            (Self::Zwlr(d), None) => d.set_selection(None),
            _ => {}
        }
    }

    pub(in crate::clipboard) fn set_primary_selection(
        &self,
        source: Option<&DataControlSource>,
    ) -> bool {
        match (self, source) {
            (Self::Ext(d), Some(DataControlSource::Ext(s))) => {
                d.set_primary_selection(Some(s));
                true
            }
            (Self::Ext(d), None) => {
                d.set_primary_selection(None);
                true
            }
            (Self::Zwlr(d), Some(DataControlSource::Zwlr(s))) if d.version() >= 2 => {
                d.set_primary_selection(Some(s));
                true
            }
            (Self::Zwlr(d), None) if d.version() >= 2 => {
                d.set_primary_selection(None);
                true
            }
            _ => false,
        }
    }
}

impl DataControlSource {
    pub(in crate::clipboard) fn offer(&self, mime: String) {
        match self {
            Self::Ext(s) => s.offer(mime),
            Self::Zwlr(s) => s.offer(mime),
        }
    }
}

impl DataControlOffer {
    pub(in crate::clipboard) fn protocol_id(&self) -> u32 {
        match self {
            Self::Ext(o) => o.id().protocol_id(),
            Self::Zwlr(o) => o.id().protocol_id(),
        }
    }

    pub(in crate::clipboard) fn receive(&self, mime: String, fd: BorrowedFd<'_>) {
        match self {
            Self::Ext(o) => o.receive(mime, fd),
            Self::Zwlr(o) => o.receive(mime, fd),
        }
    }
}

/// Protocol-agnostic callbacks driven by [`impl_data_control_dispatch!`].
pub(in crate::clipboard) trait DataControlHandler: Sized {
    fn add_seat(&mut self, seat_id: u32, seat: WlSeat, qh: &QueueHandle<Self>);
    fn has_seat(&self, seat_id: u32) -> bool;
    fn remove_seat(&mut self, seat_id: u32);
    fn on_data_offer(&mut self, offer: DataControlOffer);
    fn on_selection(&mut self, seat_id: u32, kind: SelectionKind, offer: Option<DataControlOffer>);
    fn on_offer_mime(&mut self, _offer_id: u32, _mime_type: String) {}
    fn on_source_send(&mut self, _source_id: u64, _mime_type: String, _fd: OwnedFd) {}
    fn on_source_cancelled(&mut self, _source_id: u64) {}
}

/// Binds every initial `wl_seat` global in `globals` and registers it with `state`.
pub(in crate::clipboard) fn bind_seats<D>(globals: &GlobalList, state: &mut D, qh: &QueueHandle<D>)
where
    D: DataControlHandler + Dispatch<WlSeat, u32> + 'static,
{
    let seats: Vec<(u32, u32)> = globals.contents().with_list(|list| {
        list.iter()
            .filter(|g| g.interface == WlSeat::interface().name)
            .map(|g| (g.name, g.version))
            .collect()
    });
    for (name, version) in seats {
        let seat = globals
            .registry()
            .bind::<WlSeat, u32, _>(name, version.min(5), qh, name);
        state.add_seat(name, seat, qh);
    }
}

/// Performs a `wl_display.sync` roundtrip bounded by `timeout`, returning `false` on timeout,
/// socket error, or disconnect so an unresponsive compositor cannot wedge the caller.
#[allow(unsafe_code)]
pub(in crate::clipboard) fn roundtrip_bounded<D>(
    conn: &Connection,
    queue: &mut EventQueue<D>,
    state: &mut D,
    timeout: Duration,
) -> bool
where
    D: Dispatch<WlCallback, Arc<AtomicBool>> + 'static,
{
    let done = Arc::new(AtomicBool::new(false));
    let qh = queue.handle();
    let _cb = conn.display().sync(&qh, Arc::clone(&done));
    let deadline = rune_core::time::now() + timeout;
    while !done.load(Ordering::Acquire) {
        if queue.flush().is_err() {
            return false;
        }
        match queue.dispatch_pending(state) {
            Ok(n) if n > 0 => continue,
            Ok(_) => {}
            Err(_) => return false,
        }
        if done.load(Ordering::Acquire) {
            break;
        }
        let Some(guard) = queue.prepare_read() else {
            continue;
        };
        let rem = deadline.saturating_duration_since(rune_core::time::now());
        if rem.is_zero() {
            drop(guard);
            return false;
        }
        let timeout_ms = i32::try_from(rem.as_millis().max(1)).unwrap_or(i32::MAX);
        let mut pfd = libc::pollfd {
            fd: guard.connection_fd().as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: `pfd.fd` is valid for the lifetime of `guard`.
        let ret = unsafe { libc::poll(&mut pfd, 1, timeout_ms) };
        if ret < 0 {
            drop(guard);
            if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return false;
        }
        if ret == 0 {
            drop(guard);
            return false;
        }
        if pfd.revents & libc::POLLIN != 0 {
            if let Err(err) = guard.read() {
                let would_block = matches!(
                    &err,
                    wayland_client::backend::WaylandError::Io(io_err)
                        if io_err.kind() == std::io::ErrorKind::WouldBlock
                );
                if !would_block {
                    return false;
                }
            }
        } else {
            drop(guard);
        }
        if pfd.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
            return false;
        }
    }
    true
}

/// Waits for readable Wayland events or a `wake` signal and reads incoming bytes into `queue`.
/// Returns `false` when the Wayland connection closed or errored.
#[allow(unsafe_code)]
pub(in crate::clipboard) fn poll_queue<D>(queue: &mut EventQueue<D>, wake: &StopSignal) -> bool {
    let Some(guard) = queue.prepare_read() else {
        return true;
    };
    let wl_fd = guard.connection_fd().as_raw_fd();
    let wfd = wake.poll_fd();
    let mut pfds = [
        libc::pollfd {
            fd: wl_fd,
            events: libc::POLLIN,
            revents: 0,
        },
        libc::pollfd {
            fd: wfd,
            events: libc::POLLIN,
            revents: 0,
        },
    ];
    // SAFETY: `wl_fd` is guarded by `guard` and `wfd` is owned by `wake`.
    let ret = unsafe { libc::poll(pfds.as_mut_ptr(), 2, -1) };
    if ret < 0 {
        drop(guard);
        return std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted;
    }
    if pfds[1].revents != 0 {
        wake.drain();
    }
    if pfds[0].revents & libc::POLLIN != 0 {
        if let Err(err) = guard.read() {
            let would_block = matches!(
                &err,
                wayland_client::backend::WaylandError::Io(io_err)
                    if io_err.kind() == std::io::ErrorKind::WouldBlock
            );
            if !would_block {
                return false;
            }
        }
    } else {
        drop(guard);
    }
    pfds[0].revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) == 0
}

macro_rules! impl_data_control_dispatch {
    ($state:ty) => {
        impl ::wayland_client::Dispatch<
            ::wayland_client::protocol::wl_registry::WlRegistry,
            ::wayland_client::globals::GlobalListContents,
        > for $state
        {
            fn event(
                state: &mut Self,
                registry: &::wayland_client::protocol::wl_registry::WlRegistry,
                event: ::wayland_client::protocol::wl_registry::Event,
                _: &::wayland_client::globals::GlobalListContents,
                _: &::wayland_client::Connection,
                qh: &::wayland_client::QueueHandle<Self>,
            ) {
                use ::wayland_client::Proxy;
                use ::wayland_client::protocol::wl_registry;
                use ::wayland_client::protocol::wl_seat::WlSeat;
                use $crate::clipboard::wayland::protocol::DataControlHandler;
                match event {
                    wl_registry::Event::Global { name, interface, version }
                        if interface == WlSeat::interface().name =>
                    {
                        let seat = registry.bind::<WlSeat, u32, _>(name, version.min(5), qh, name);
                        DataControlHandler::add_seat(state, name, seat, qh);
                    }
                    wl_registry::Event::GlobalRemove { name }
                        if DataControlHandler::has_seat(state, name) =>
                    {
                        DataControlHandler::remove_seat(state, name);
                    }
                    _ => {}
                }
            }
        }

        impl ::wayland_client::Dispatch<
            ::wayland_client::protocol::wl_callback::WlCallback,
            ::std::sync::Arc<::std::sync::atomic::AtomicBool>,
        > for $state
        {
            fn event(
                _: &mut Self,
                _: &::wayland_client::protocol::wl_callback::WlCallback,
                event: ::wayland_client::protocol::wl_callback::Event,
                done: &::std::sync::Arc<::std::sync::atomic::AtomicBool>,
                _: &::wayland_client::Connection,
                _: &::wayland_client::QueueHandle<Self>,
            ) {
                if matches!(
                    event,
                    ::wayland_client::protocol::wl_callback::Event::Done { .. }
                ) {
                    done.store(true, ::std::sync::atomic::Ordering::Release);
                }
            }
        }

        impl ::wayland_client::Dispatch<::wayland_client::protocol::wl_seat::WlSeat, u32>
            for $state
        {
            fn event(
                _: &mut Self,
                _: &::wayland_client::protocol::wl_seat::WlSeat,
                _: ::wayland_client::protocol::wl_seat::Event,
                _: &u32,
                _: &::wayland_client::Connection,
                _: &::wayland_client::QueueHandle<Self>,
            ) {
            }
        }

        $crate::clipboard::wayland::protocol::impl_data_control_dispatch!(
            @variant
            $state,
            Ext,
            manager = [wayland_protocols::ext::data_control::v1::client::ext_data_control_manager_v1::ExtDataControlManagerV1],
            device = [wayland_protocols::ext::data_control::v1::client::ext_data_control_device_v1 => ExtDataControlDeviceV1],
            offer = [wayland_protocols::ext::data_control::v1::client::ext_data_control_offer_v1 => ExtDataControlOfferV1],
            source = [wayland_protocols::ext::data_control::v1::client::ext_data_control_source_v1 => ExtDataControlSourceV1],
        );

        $crate::clipboard::wayland::protocol::impl_data_control_dispatch!(
            @variant
            $state,
            Zwlr,
            manager = [wayland_protocols_wlr::data_control::v1::client::zwlr_data_control_manager_v1::ZwlrDataControlManagerV1],
            device = [wayland_protocols_wlr::data_control::v1::client::zwlr_data_control_device_v1 => ZwlrDataControlDeviceV1],
            offer = [wayland_protocols_wlr::data_control::v1::client::zwlr_data_control_offer_v1 => ZwlrDataControlOfferV1],
            source = [wayland_protocols_wlr::data_control::v1::client::zwlr_data_control_source_v1 => ZwlrDataControlSourceV1],
        );
    };
    (
        @variant
        $state:ty,
        $variant:ident,
        manager = [$($mgr:ident)::+],
        device = [$($dev_mod:ident)::+ => $dev:ident],
        offer = [$($offer_mod:ident)::+ => $offer:ident],
        source = [$($src_mod:ident)::+ => $src:ident],
    ) => {
        impl ::wayland_client::Dispatch<::$($mgr)::+, ()> for $state {
            fn event(
                _: &mut Self,
                _: &::$($mgr)::+,
                _: <::$($mgr)::+ as ::wayland_client::Proxy>::Event,
                _: &(),
                _: &::wayland_client::Connection,
                _: &::wayland_client::QueueHandle<Self>,
            ) {
            }
        }

        impl ::wayland_client::Dispatch<::$($dev_mod)::+::$dev, u32> for $state {
            fn event(
                state: &mut Self,
                _: &::$($dev_mod)::+::$dev,
                event: ::$($dev_mod)::+::Event,
                seat_id: &u32,
                _: &::wayland_client::Connection,
                _: &::wayland_client::QueueHandle<Self>,
            ) {
                use $crate::clipboard::offer::SelectionKind;
                use $crate::clipboard::wayland::protocol::{DataControlHandler, DataControlOffer};
                match event {
                    ::$($dev_mod)::+::Event::DataOffer { id } => {
                        DataControlHandler::on_data_offer(state, DataControlOffer::$variant(id));
                    }
                    ::$($dev_mod)::+::Event::Selection { id } => {
                        DataControlHandler::on_selection(
                            state,
                            *seat_id,
                            SelectionKind::Clipboard,
                            id.map(DataControlOffer::$variant),
                        );
                    }
                    ::$($dev_mod)::+::Event::PrimarySelection { id } => {
                        DataControlHandler::on_selection(
                            state,
                            *seat_id,
                            SelectionKind::Primary,
                            id.map(DataControlOffer::$variant),
                        );
                    }
                    ::$($dev_mod)::+::Event::Finished => {
                        DataControlHandler::remove_seat(state, *seat_id);
                    }
                    _ => {}
                }
            }

            ::wayland_client::event_created_child!($state, ::$($dev_mod)::+::$dev, [
                ::$($dev_mod)::+::EVT_DATA_OFFER_OPCODE => (::$($offer_mod)::+::$offer, ()),
            ]);
        }

        impl ::wayland_client::Dispatch<::$($offer_mod)::+::$offer, ()> for $state {
            fn event(
                state: &mut Self,
                offer: &::$($offer_mod)::+::$offer,
                event: ::$($offer_mod)::+::Event,
                _: &(),
                _: &::wayland_client::Connection,
                _: &::wayland_client::QueueHandle<Self>,
            ) {
                if let ::$($offer_mod)::+::Event::Offer { mime_type } = event {
                    $crate::clipboard::wayland::protocol::DataControlHandler::on_offer_mime(
                        state,
                        ::wayland_client::Proxy::id(offer).protocol_id(),
                        mime_type,
                    );
                }
            }
        }

        impl ::wayland_client::Dispatch<::$($src_mod)::+::$src, u64> for $state {
            fn event(
                state: &mut Self,
                _: &::$($src_mod)::+::$src,
                event: ::$($src_mod)::+::Event,
                source_id: &u64,
                _: &::wayland_client::Connection,
                _: &::wayland_client::QueueHandle<Self>,
            ) {
                use $crate::clipboard::wayland::protocol::DataControlHandler;
                match event {
                    ::$($src_mod)::+::Event::Send { mime_type, fd } => {
                        DataControlHandler::on_source_send(state, *source_id, mime_type, fd);
                    }
                    ::$($src_mod)::+::Event::Cancelled => {
                        DataControlHandler::on_source_cancelled(state, *source_id);
                    }
                    _ => {}
                }
            }
        }
    };
}

pub(in crate::clipboard) use impl_data_control_dispatch;
