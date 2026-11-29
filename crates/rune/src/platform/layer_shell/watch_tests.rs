use std::io::Write;
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use super::Watch;

#[test]
fn watch_drop_signals_and_joins_idle_socket_thread() -> std::io::Result<()> {
    let (client, _server) = UnixStream::pair()?;
    let probe = Arc::new(());
    let held = probe.clone();
    let watch = Watch::spawn(client.as_raw_fd(), Arc::new(move || {
        let _keep = &held;
    }));
    // Dropping `watch` must wake `poll(2)` and join the background thread before returning so
    // `client` cannot be closed while the thread still polls its raw fd.
    drop(watch);
    assert_eq!(Arc::strong_count(&probe), 1, "watch thread must be joined before Watch::drop returns");
    drop(client);
    Ok(())
}

#[test]
fn watch_drop_joins_thread_parked_in_turn_wait() -> std::io::Result<()> {
    let (client, mut server) = UnixStream::pair()?;
    let probe = Arc::new(());
    let held = probe.clone();
    let (woke_tx, woke_rx) = mpsc::channel();
    let watch = Watch::spawn(client.as_raw_fd(), Arc::new(move || {
        let _keep = &held;
        let _ = woke_tx.send(());
    }));
    server.write_all(&[1])?;
    woke_rx.recv_timeout(Duration::from_secs(5)).expect("watch thread woke on readable socket");
    // Drop without calling `turned()`: the thread may be parked in `wait_timeout_while` and
    // must still exit and join before `drop` returns.
    drop(watch);
    assert_eq!(Arc::strong_count(&probe), 1, "parked watch thread must join before Watch::drop returns");
    drop(client);
    Ok(())
}

#[test]
fn watch_drop_from_wake_callback_does_not_deadlock() -> std::io::Result<()> {
    struct Done(mpsc::Sender<()>);
    impl Drop for Done {
        fn drop(&mut self) {
            let _ = self.0.send(());
        }
    }

    let (client, mut server) = UnixStream::pair()?;
    let holder: Arc<Mutex<Option<Watch>>> = Arc::new(Mutex::new(None));
    let holder_in_wake = holder.clone();
    let (done_tx, done_rx) = mpsc::channel();
    let done = Done(done_tx);
    {
        let mut slot = holder.lock().unwrap();
        *slot = Some(Watch::spawn(client.as_raw_fd(), Arc::new(move || {
            let _done = &done;
            drop(holder_in_wake.lock().unwrap().take());
        })));
    }
    server.write_all(&[1])?;
    done_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("watch thread must exit without deadlocking when Watch drops inside its own wake");
    drop(client);
    Ok(())
}
