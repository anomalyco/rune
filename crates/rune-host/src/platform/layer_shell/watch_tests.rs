use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use super::Watch;

#[test]
fn turned_wakes_parked_watcher_immediately_without_polling() -> std::io::Result<()> {
    let (mut client, mut server) = UnixStream::pair()?;
    let (woke_tx, woke_rx) = mpsc::channel();
    let watch = Watch::spawn(
        client.as_raw_fd(),
        Arc::new(move || {
            woke_tx.send(()).ok();
        }),
    );

    server.write_all(&[1])?;
    woke_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("watcher must wake when socket becomes readable");

    // Without `turned()`, the watcher stays parked on the condvar rather than polling at 10 Hz.
    assert_eq!(
        woke_rx.recv_timeout(Duration::from_millis(250)),
        Err(mpsc::RecvTimeoutError::Timeout),
        "watcher must stay parked without polling until turned() or drop",
    );

    let turned_at = crate::time::now();
    watch.turned();
    woke_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("turned() must wake parked watcher to re-poll unread socket");
    assert!(
        turned_at.elapsed() < Duration::from_secs(2),
        "turned() must wake parked watcher promptly",
    );

    // Draining the socket before `turned()` returns the watcher to quiet `poll(2)` waiting.
    let mut buf = [0u8; 1];
    client.read_exact(&mut buf)?;
    watch.turned();
    assert_eq!(
        woke_rx.recv_timeout(Duration::from_millis(150)),
        Err(mpsc::RecvTimeoutError::Timeout),
        "drained socket must stay quiet after turned()",
    );

    server.write_all(&[2])?;
    woke_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("watcher must wake again when new data arrives");

    drop(watch);
    drop(client);
    Ok(())
}

#[test]
fn turned_during_wake_is_not_lost() -> std::io::Result<()> {
    let (client, mut server) = UnixStream::pair()?;
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let (woke_tx, woke_rx) = mpsc::channel();
    let entered_tx = Mutex::new(Some(entered_tx));
    let release_rx = Mutex::new(Some(release_rx));
    let watch = Watch::spawn(
        client.as_raw_fd(),
        Arc::new(move || {
            woke_tx.send(()).ok();
            if let Some(tx) = entered_tx.lock().unwrap().take() {
                tx.send(()).ok();
                if let Some(rx) = release_rx.lock().unwrap().take() {
                    rx.recv_timeout(Duration::from_secs(5)).ok();
                }
            }
        }),
    );

    server.write_all(&[1])?;
    entered_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("watcher must enter first wake");
    woke_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("first wake must be recorded");

    // Advance `turns` after `before` is snapshotted and before `wait_while` locks `turns`.
    watch.turned();
    release_tx.send(()).ok();

    woke_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("turn recorded during wake must not be lost before wait_while");

    drop(watch);
    drop(client);
    Ok(())
}

#[test]
fn drop_while_wake_runs_joins_without_deadlock() -> std::io::Result<()> {
    let (client, mut server) = UnixStream::pair()?;
    let probe = Arc::new(());
    let held = Arc::clone(&probe);
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let entered_tx = Mutex::new(Some(entered_tx));
    let release_rx = Mutex::new(Some(release_rx));
    let watch = Watch::spawn(
        client.as_raw_fd(),
        Arc::new(move || {
            let _keep = &held;
            if let Some(tx) = entered_tx.lock().unwrap().take() {
                tx.send(()).ok();
                if let Some(rx) = release_rx.lock().unwrap().take() {
                    rx.recv_timeout(Duration::from_secs(5)).ok();
                }
            }
        }),
    );

    server.write_all(&[1])?;
    entered_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("watcher must enter wake");

    let (dropped_tx, dropped_rx) = mpsc::channel();
    let dropper = std::thread::spawn(move || {
        drop(watch);
        dropped_tx.send(()).ok();
    });

    // `Watch::drop` must wait for the in-flight `wake` to finish while storing `stop` and notifying.
    assert_eq!(
        dropped_rx.recv_timeout(Duration::from_millis(20)),
        Err(mpsc::RecvTimeoutError::Timeout),
        "Watch::drop must not return while wake is still running",
    );
    release_tx.send(()).ok();

    dropped_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("Watch::drop must join promptly once wake returns");
    dropper.join().expect("dropper thread joined");
    assert_eq!(
        Arc::strong_count(&probe),
        1,
        "watch thread must be joined before Watch::drop returns",
    );
    drop(client);
    Ok(())
}

#[test]
fn drop_racing_wake_exit_never_deadlocks() -> std::io::Result<()> {
    for _ in 0..32 {
        let (client, mut server) = UnixStream::pair()?;
        let probe = Arc::new(());
        let held = Arc::clone(&probe);
        let (woke_tx, woke_rx) = mpsc::channel();
        let watch = Watch::spawn(
            client.as_raw_fd(),
            Arc::new(move || {
                let _keep = &held;
                woke_tx.send(()).ok();
            }),
        );

        server.write_all(&[1])?;
        woke_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("watcher must wake");

        let (dropped_tx, dropped_rx) = mpsc::channel();
        let dropper = std::thread::spawn(move || {
            drop(watch);
            dropped_tx.send(()).ok();
        });
        dropped_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("Watch::drop must not deadlock racing wake() into wait_while");
        dropper.join().expect("dropper thread joined");
        assert_eq!(Arc::strong_count(&probe), 1);
        drop(client);
    }
    Ok(())
}

#[test]
fn drop_from_wake_callback_exits_without_deadlock() -> std::io::Result<()> {
    struct Done(mpsc::Sender<()>);
    impl Drop for Done {
        fn drop(&mut self) {
            self.0.send(()).ok();
        }
    }

    let (client, mut server) = UnixStream::pair()?;
    let holder: Arc<Mutex<Option<Watch>>> = Arc::new(Mutex::new(None));
    let holder_in_wake = Arc::clone(&holder);
    let (done_tx, done_rx) = mpsc::channel();
    let done = Done(done_tx);
    *holder.lock().unwrap() = Some(Watch::spawn(
        client.as_raw_fd(),
        Arc::new(move || {
            let _done = &done;
            let taken = holder_in_wake.lock().unwrap().take();
            drop(taken);
        }),
    ));

    server.write_all(&[1])?;
    done_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("watch thread must exit without deadlocking when dropped inside wake");
    drop(client);
    Ok(())
}
