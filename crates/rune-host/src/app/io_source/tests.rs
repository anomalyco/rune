//! Unit tests for `AppHandle` native I/O source hub, lifecycle, and callback dispatch.

use std::collections::HashMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Mutex};

use super::hub::{IoBackend, IoSourceHub};
use super::{IoAction, IoControl, IoInterest, IoReadiness, IoSourceError, IoSourceHandle};
use crate::app::requests::Shared;
use crate::el::Tx;

#[derive(Default)]
struct MockState {
    next_id: u64,
    active: HashMap<u64, IoInterest>,
    closed: bool,
    fail_next: Option<IoSourceError>,
}

#[derive(Default)]
struct MockBackend {
    state: Mutex<MockState>,
}

impl MockBackend {
    fn alloc(&self, interest: IoInterest) -> Result<u64, IoSourceError> {
        let mut st = crate::sync::lock_unpoisoned(&self.state);
        if let Some(err) = st.fail_next.take() {
            return Err(err);
        }
        if st.closed {
            return Err(IoSourceError::NotRunning);
        }
        st.next_id += 1;
        let id = st.next_id;
        st.active.insert(id, interest);
        Ok(id)
    }

    fn interest_of(&self, id: u64) -> Option<IoInterest> {
        crate::sync::lock_unpoisoned(&self.state).active.get(&id).copied()
    }

    fn is_closed(&self) -> bool {
        crate::sync::lock_unpoisoned(&self.state).closed
    }

    fn active_len(&self) -> usize {
        crate::sync::lock_unpoisoned(&self.state).active.len()
    }
}

impl IoBackend for MockBackend {
    #[cfg(unix)]
    fn register_fd(
        &self,
        _fd: std::os::fd::BorrowedFd<'_>,
        interest: IoInterest,
    ) -> Result<u64, IoSourceError> {
        self.alloc(interest)
    }

    fn set_interest(&self, id: u64, interest: IoInterest) -> bool {
        let mut st = crate::sync::lock_unpoisoned(&self.state);
        if st.closed {
            return false;
        }
        if let Some(slot) = st.active.get_mut(&id) {
            *slot = interest;
            true
        } else {
            false
        }
    }

    fn remove(&self, id: u64) -> bool {
        crate::sync::lock_unpoisoned(&self.state).active.remove(&id).is_some()
    }

    fn close(&self) {
        let mut st = crate::sync::lock_unpoisoned(&self.state);
        st.closed = true;
        st.active.clear();
    }
}

fn register_mock<S: 'static>(
    hub: &Arc<IoSourceHub>,
    backend: &Arc<MockBackend>,
    shared: &Arc<Shared<S>>,
    interest: IoInterest,
    on_ready: impl FnMut(&mut S, IoReadiness, &mut Tx) -> IoControl + Send + 'static,
) -> Result<IoSourceHandle, IoSourceError> {
    let b = Arc::clone(backend);
    hub.register_with(shared, interest, Box::new(on_ready), move |_, i| b.alloc(i))
}

fn drain_updates<S: 'static>(shared: &Shared<S>, state: &mut S) -> Vec<bool> {
    let mut results = Vec::new();
    for f in shared.take_updates() {
        let mut tx = Tx::default();
        results.push(f(state, &mut tx));
    }
    results
}

#[test]
fn interest_and_readiness_bit_ops() {
    let mut interest = IoInterest::READ | IoInterest::WRITE;
    assert_eq!(interest, IoInterest::READ_WRITE);
    assert!(interest.is_readable() && interest.is_writable() && !interest.is_empty());
    interest = interest.without(IoInterest::WRITE);
    assert_eq!(interest, IoInterest::READ);
    interest &= IoInterest::WRITE;
    assert!(interest.is_empty());

    let mut ready = IoReadiness::READABLE | IoReadiness::HANGUP;
    assert!(ready.is_readable() && ready.is_hangup() && ready.is_closed_or_error());
    assert!(!ready.is_writable() && !ready.is_error());
    ready |= IoReadiness::ERROR;
    assert!(ready.is_error());
    assert_eq!(IoReadiness::from_bits_truncate(0xff).bits(), 0x0f);
    assert_eq!(IoControl::REDRAW, IoControl { changed: true, action: IoAction::Keep });
    assert_eq!(IoControl::KEEP, IoControl { changed: false, action: IoAction::Keep });
    assert_eq!(IoControl::REMOVE, IoControl { changed: false, action: IoAction::Remove });
    assert_eq!(
        IoControl::REMOVE_AND_REDRAW,
        IoControl { changed: true, action: IoAction::Remove }
    );
}

#[test]
fn not_running_and_unsupported_states() {
    let hub = IoSourceHub::new();
    let backend = Arc::new(MockBackend::default());
    let shared = Arc::new(Shared::<u32>::default());

    assert_eq!(
        register_mock(&hub, &backend, &shared, IoInterest::READ, |_, _, _| IoControl::KEEP)
            .unwrap_err(),
        IoSourceError::NotRunning
    );

    let generation = hub.enter(None);
    assert_eq!(
        register_mock(&hub, &backend, &shared, IoInterest::READ, |_, _, _| IoControl::KEEP)
            .unwrap_err(),
        IoSourceError::Unsupported
    );
    hub.shutdown(generation);

    let generation = hub.enter(Some(Arc::clone(&backend) as Arc<dyn IoBackend>));
    shared.close_host();
    assert_eq!(
        register_mock(&hub, &backend, &shared, IoInterest::READ, |_, _, _| IoControl::KEEP)
            .unwrap_err(),
        IoSourceError::NotRunning
    );
    hub.shutdown(generation);
}

#[test]
fn readable_writable_dispatch_interest_update_and_redraw_flag() {
    let hub = IoSourceHub::new();
    let backend = Arc::new(MockBackend::default());
    let generation = hub.enter(Some(Arc::clone(&backend) as Arc<dyn IoBackend>));
    let shared = Arc::new(Shared::<Vec<IoReadiness>>::default());
    let mut state = Vec::new();

    let handle = register_mock(&hub, &backend, &shared, IoInterest::READ_WRITE, |s, ready, _| {
        s.push(ready);
        if ready.is_writable() {
            IoControl::set_interest(IoInterest::READ, false)
        } else {
            IoControl::REDRAW
        }
    })
    .expect("register");
    let id = handle.id();
    assert_eq!(backend.interest_of(id), Some(IoInterest::READ_WRITE));

    assert!(hub.dispatch(id, IoReadiness::WRITABLE));
    assert_eq!(drain_updates(&shared, &mut state), [false]);
    assert_eq!(backend.interest_of(id), Some(IoInterest::READ));

    assert!(hub.dispatch(id, IoReadiness::READABLE));
    assert_eq!(drain_updates(&shared, &mut state), [true]);
    assert_eq!(state, [IoReadiness::WRITABLE, IoReadiness::READABLE]);

    assert!(handle.set_interest(IoInterest::NONE));
    assert_eq!(backend.interest_of(id), Some(IoInterest::NONE));

    handle.remove();
    assert_eq!(backend.interest_of(id), None);
    assert!(!hub.dispatch(id, IoReadiness::READABLE));
    hub.shutdown(generation);
}

#[test]
fn drop_cancels_already_queued_notification() {
    let hub = IoSourceHub::new();
    let backend = Arc::new(MockBackend::default());
    let generation = hub.enter(Some(Arc::clone(&backend) as Arc<dyn IoBackend>));
    let shared = Arc::new(Shared::<u32>::default());
    let mut state = 0u32;

    let handle = register_mock(&hub, &backend, &shared, IoInterest::READ, |s, _, _| {
        *s += 1;
        IoControl::REDRAW
    })
    .expect("register");
    let id = handle.id();

    assert!(hub.dispatch(id, IoReadiness::READABLE));
    drop(handle);
    assert_eq!(drain_updates(&shared, &mut state), [false]);
    assert_eq!(state, 0);
    assert_eq!(backend.active_len(), 0);
    hub.shutdown(generation);
}

#[test]
fn hangup_and_error_deliver_once_and_auto_unregister() {
    for terminal in [IoReadiness::HANGUP, IoReadiness::READABLE | IoReadiness::HANGUP, IoReadiness::ERROR] {
        let hub = IoSourceHub::new();
        let backend = Arc::new(MockBackend::default());
        let generation = hub.enter(Some(Arc::clone(&backend) as Arc<dyn IoBackend>));
        let shared = Arc::new(Shared::<Vec<IoReadiness>>::default());
        let mut state = Vec::new();

        let handle = register_mock(&hub, &backend, &shared, IoInterest::READ, |s, ready, _| {
            s.push(ready);
            // Even when the callback asks to stay registered, hangup/error must unregister.
            IoControl::REDRAW
        })
        .expect("register");
        let id = handle.id();

        assert!(hub.dispatch(id, terminal));
        assert_eq!(drain_updates(&shared, &mut state), [true]);
        assert_eq!(state, [terminal]);
        assert!(!handle.is_active());
        assert!(!handle.set_interest(IoInterest::READ));
        assert_eq!(backend.interest_of(id), None);
        assert!(!hub.dispatch(id, IoReadiness::READABLE));
        hub.shutdown(generation);
    }
}

#[test]
fn callback_reentrant_drop_and_register_do_not_deadlock() {
    struct State {
        first: Option<IoSourceHandle>,
        second: Option<IoSourceHandle>,
        hits: u32,
    }

    let hub = IoSourceHub::new();
    let backend = Arc::new(MockBackend::default());
    let generation = hub.enter(Some(Arc::clone(&backend) as Arc<dyn IoBackend>));
    let shared = Arc::new(Shared::<State>::default());

    let hub_cb = Arc::clone(&hub);
    let backend_cb = Arc::clone(&backend);
    let shared_cb = Arc::clone(&shared);
    let first = register_mock(&hub, &backend, &shared, IoInterest::READ, move |s, _, _| {
        s.hits += 1;
        // Drop own handle and register a replacement from inside the callback.
        drop(s.first.take());
        let next = register_mock(&hub_cb, &backend_cb, &shared_cb, IoInterest::READ, |s2, _, _| {
            s2.hits += 10;
            IoControl::REMOVE_AND_REDRAW
        })
        .expect("reentrant register");
        s.second = Some(next);
        // Must not resurrect the dropped `first` source.
        IoControl::set_interest(IoInterest::READ_WRITE, true)
    })
    .expect("register first");
    let first_id = first.id();
    let mut state = State { first: Some(first), second: None, hits: 0 };

    assert!(hub.dispatch(first_id, IoReadiness::READABLE));
    assert_eq!(drain_updates(&shared, &mut state), [true]);
    assert_eq!(state.hits, 1);
    assert_eq!(backend.interest_of(first_id), None);

    let second_id = state.second.as_ref().expect("second registered").id();
    assert!(hub.dispatch(second_id, IoReadiness::READABLE));
    assert_eq!(drain_updates(&shared, &mut state), [true]);
    assert_eq!(state.hits, 11);
    assert_eq!(backend.interest_of(second_id), None);
    assert!(!state.second.as_ref().unwrap().is_active());
    hub.shutdown(generation);
}

#[test]
fn callback_panic_unregisters_source() {
    let hub = IoSourceHub::new();
    let backend = Arc::new(MockBackend::default());
    let generation = hub.enter(Some(Arc::clone(&backend) as Arc<dyn IoBackend>));
    let shared = Arc::new(Shared::<()>::default());

    let handle = register_mock(&hub, &backend, &shared, IoInterest::READ, |_, _, _| {
        panic!("boom in io callback");
    })
    .expect("register");
    let id = handle.id();

    assert!(hub.dispatch(id, IoReadiness::READABLE));
    let res = catch_unwind(AssertUnwindSafe(|| {
        drain_updates(&shared, &mut ());
    }));
    assert!(res.is_err());
    assert!(!handle.is_active());
    assert_eq!(backend.interest_of(id), None);
    hub.shutdown(generation);
}

#[test]
fn owner_cleanup_shutdown_and_generation_isolation() {
    let hub = IoSourceHub::new();
    let backend1 = Arc::new(MockBackend::default());
    let gen1 = hub.enter(Some(Arc::clone(&backend1) as Arc<dyn IoBackend>));
    let app_a = Arc::new(Shared::<()>::default());
    let app_b = Arc::new(Shared::<()>::default());

    let ha = register_mock(&hub, &backend1, &app_a, IoInterest::READ, |_, _, _| IoControl::KEEP)
        .expect("a");
    let hb = register_mock(&hub, &backend1, &app_b, IoInterest::READ, |_, _, _| IoControl::KEEP)
        .expect("b");

    hub.remove_for_owner(app_a.core.id());
    assert!(!ha.is_active());
    assert!(hb.is_active());
    assert_eq!(backend1.interest_of(ha.id()), None);
    assert_eq!(backend1.interest_of(hb.id()), Some(IoInterest::READ));

    hub.shutdown(gen1);
    assert!(backend1.is_closed());
    assert!(!hb.is_active());

    // Start a second generation whose IDs restart at 1; stale handles must not affect it.
    let backend2 = Arc::new(MockBackend::default());
    let gen2 = hub.enter(Some(Arc::clone(&backend2) as Arc<dyn IoBackend>));
    let h2 = register_mock(&hub, &backend2, &app_b, IoInterest::READ, |_, _, _| IoControl::KEEP)
        .expect("gen2");
    assert_eq!(h2.id(), ha.id());
    assert!(!ha.set_interest(IoInterest::WRITE));
    drop(ha);
    drop(hb);
    assert!(h2.is_active());
    assert_eq!(backend2.interest_of(h2.id()), Some(IoInterest::READ));
    hub.shutdown(gen2);
}

#[cfg(unix)]
#[test]
fn nonblocking_unix_stream_drains_without_blocking() {
    use std::io::{ErrorKind, Read, Write};
    use std::os::fd::AsFd;
    use std::os::unix::net::UnixStream;

    let (mut reader, mut writer) = UnixStream::pair().expect("socketpair");
    reader.set_nonblocking(true).expect("nonblocking");

    let hub = IoSourceHub::new();
    let backend = Arc::new(MockBackend::default());
    let generation = hub.enter(Some(Arc::clone(&backend) as Arc<dyn IoBackend>));
    let shared = Arc::new(Shared::<Vec<u8>>::default());
    let mut state = Vec::new();

    let source = crate::app::io_source::NativeIoSource::from(reader.as_fd());
    let fd_dup = source.as_fd().try_clone_to_owned().expect("dup");
    let handle = hub
        .register_with(
            &shared,
            IoInterest::READ,
            Box::new(move |out, ready, _| {
                if !ready.is_readable() {
                    return IoControl::KEEP;
                }
                let mut changed = false;
                let mut buf = [0u8; 16];
                loop {
                    match reader.read(&mut buf) {
                        Ok(0) => return IoControl::remove(changed),
                        Ok(n) => {
                            out.extend_from_slice(&buf[..n]);
                            changed = true;
                        }
                        Err(err) if err.kind() == ErrorKind::WouldBlock => break,
                        Err(err) if err.kind() == ErrorKind::Interrupted => continue,
                        Err(_) => return IoControl::remove(changed),
                    }
                }
                IoControl::keep(changed)
            }),
            |b, i| b.register_fd(fd_dup.as_fd(), i),
        )
        .expect("register");

    writer.write_all(b"hello from pty").expect("write");
    assert!(hub.dispatch(handle.id(), IoReadiness::READABLE));
    assert_eq!(drain_updates(&shared, &mut state), [true]);
    assert_eq!(state, b"hello from pty");
    assert!(handle.is_active());

    // Spurious readable notification with empty non-blocking stream returns immediately without redraw.
    assert!(hub.dispatch(handle.id(), IoReadiness::READABLE));
    assert_eq!(drain_updates(&shared, &mut state), [false]);
    hub.shutdown(generation);
}

#[cfg(unix)]
#[test]
fn app_handle_register_io_source_returns_not_running_before_start() {
    use std::os::fd::AsFd;

    let (rx, _tx) = std::io::pipe().expect("pipe");
    let handle = crate::app::AppHandle::<()> { shared: Arc::new(Shared::default()) };
    let err = handle
        .register_io_source(rx.as_fd(), IoInterest::READ, |_, _, _| IoControl::KEEP)
        .unwrap_err();
    assert_eq!(err, IoSourceError::NotRunning);
}
