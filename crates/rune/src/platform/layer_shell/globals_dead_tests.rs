//! Dead-display tests: shared globals drop without destroy requests or touching a closed display.

use super::*;

#[test]
fn dead_display_drops_shared_globals_without_sending_destroys_or_touching_closed_display() -> std::io::Result<()> {
    // 1. Marked dead while the socket is still readable: Drop must release the pool slot without
    //    sending any destroy/release requests on the wire (fails on the unguarded drop).
    let (client, server) = UnixStream::pair()?;
    let (counts, server_thread) =
        spawn_counting_compositor_with(server, true, true, MockBlur::Ext { initial_caps: 1 });
    let Ok(host) = Connection::from_socket(client) else {
        return Ok(());
    };
    let wl = WaylandDisplayHandle::new(NonNull::new(host.display().id().as_ptr().cast()).unwrap());
    let key = wl.display.as_ptr() as usize;
    let globals = super::super::SharedGlobals::acquire_display(wl).expect("acquire_display");
    assert!(globals.layer_shell().is_some(), "layer shell bound");
    let _ = globals.ensure_blur_bound();
    assert!(globals.output(5).is_some(), "output 5 bound");
    host.roundtrip().unwrap();

    super::super::SharedGlobals::mark_display_dead(key);
    assert!(globals.is_dead());
    drop(globals);
    assert!(super::super::pool().get(key).is_none(), "dead globals still release their pool entry");

    host.roundtrip().unwrap();
    drop(host);
    server_thread.join().unwrap();
    {
        let c = counts.lock().unwrap();
        assert_eq!(c.ext_blur_destroyed, 0, "dead drop must not destroy ext_background_effect_manager_v1");
        assert_eq!(c.shell_destroyed, 0, "dead drop must not destroy zwlr_layer_shell_v1");
        assert_eq!(c.outputs_released, 0, "dead drop must not release wl_output");
        assert_eq!(c.fixes_destroy_registry, 0, "dead drop must not invoke wl_fixes.destroy_registry");
        assert_eq!(c.fixes_destroyed, 0, "dead drop must not destroy wl_fixes");
    }

    // 2. Real compositor disconnect followed by closing the owning host Connection
    //    (wl_display_disconnect) BEFORE dropping SharedGlobals: Drop must consult last_error()
    //    via is_dead() and forget the foreign Connection instead of touching the freed wl_display.
    let (client2, server2) = UnixStream::pair()?;
    let server2_ctl = server2.try_clone()?;
    let (_counts2, server_thread2) =
        spawn_counting_compositor_with(server2, false, true, MockBlur::Ext { initial_caps: 1 });
    let Ok(host2) = Connection::from_socket(client2) else {
        return Ok(());
    };
    let wl2 = WaylandDisplayHandle::new(NonNull::new(host2.display().id().as_ptr().cast()).unwrap());
    let globals2 = super::super::SharedGlobals::acquire_display(wl2).expect("acquire_display 2");
    assert!(globals2.layer_shell().is_some());
    let _ = globals2.ensure_blur_bound();

    server2_ctl.shutdown(std::net::Shutdown::Both)?;
    host_read_once(&host2);
    assert!(globals2.dispatch_inner_queue().is_err(), "foreign backend observes fatal disconnect");
    assert!(globals2.is_dead(), "is_dead reports fatal last_error without manual mark_dead");

    drop(host2);
    drop(globals2);
    drop(server2_ctl);
    server_thread2.join().unwrap();
    Ok(())
}

#[test]
fn mark_display_dead_marks_evicted_retired_shared_globals_before_display_close() -> std::io::Result<()> {
    use std::sync::atomic::Ordering;

    // 1. Live socket: an evicted/retired SharedGlobals still held by a caller is no longer
    //    returned by pool().get(key), yet mark_display_dead(key) must mark BOTH retired and
    //    current instances dead so neither sends destroy/release requests on drop.
    let (client, server) = UnixStream::pair()?;
    let (counts, server_thread) =
        spawn_counting_compositor_with(server, true, true, MockBlur::Ext { initial_caps: 1 });
    let Ok(host) = Connection::from_socket(client) else {
        return Ok(());
    };
    let wl = WaylandDisplayHandle::new(NonNull::new(host.display().id().as_ptr().cast()).unwrap());
    let key = wl.display.as_ptr() as usize;

    let retired = super::super::SharedGlobals::acquire_display(wl).expect("acquire retired");
    assert!(retired.layer_shell().is_some());
    assert!(retired.ensure_blur_bound() >= 1);
    assert!(retired.output(5).is_some());

    // Evict `retired` by temporarily flipping its fatal flag, acquire a replacement, then clear
    // the flag to model an unmarked retired instance still owned by a long-lived wire holder.
    retired.fatal.store(true, Ordering::Release);
    let current = super::super::SharedGlobals::acquire_display(wl).expect("acquire current");
    retired.fatal.store(false, Ordering::Release);
    assert!(!Arc::ptr_eq(&retired, &current));
    assert!(super::super::pool().get(key).is_some_and(|g| Arc::ptr_eq(&g, &current)));
    assert!(!retired.is_dead());
    assert!(!current.is_dead());
    assert!(current.layer_shell().is_some());
    host.roundtrip().unwrap();

    super::super::SharedGlobals::mark_display_dead(key);
    assert!(retired.is_dead(), "mark_display_dead must mark retired SharedGlobals dead");
    assert!(current.is_dead(), "mark_display_dead must mark current SharedGlobals dead");

    drop(retired);
    drop(current);
    assert!(super::super::pool().get(key).is_none());

    host.roundtrip().unwrap();
    drop(host);
    server_thread.join().unwrap();
    {
        let c = counts.lock().unwrap();
        assert_eq!(c.ext_blur_destroyed, 0, "retired/current dead drop must not destroy ext blur");
        assert_eq!(c.shell_destroyed, 0, "retired/current dead drop must not destroy layer shell");
        assert_eq!(c.outputs_released, 0, "retired/current dead drop must not release wl_output");
        assert_eq!(c.fixes_destroy_registry, 0, "retired/current dead drop must not invoke wl_fixes");
    }

    // 2. Closed wl_display: close host Connection BEFORE dropping the retired SharedGlobals
    //    marked dead via mark_display_dead(key); must not touch freed wl_display memory.
    let (client2, server2) = UnixStream::pair()?;
    let (_counts2, server_thread2) =
        spawn_counting_compositor_with(server2, false, true, MockBlur::Ext { initial_caps: 1 });
    let Ok(host2) = Connection::from_socket(client2) else {
        return Ok(());
    };
    let wl2 = WaylandDisplayHandle::new(NonNull::new(host2.display().id().as_ptr().cast()).unwrap());
    let key2 = wl2.display.as_ptr() as usize;

    let retired2 = super::super::SharedGlobals::acquire_display(wl2).expect("acquire retired2");
    assert!(retired2.layer_shell().is_some());
    retired2.fatal.store(true, Ordering::Release);
    let current2 = super::super::SharedGlobals::acquire_display(wl2).expect("acquire current2");
    retired2.fatal.store(false, Ordering::Release);
    assert!(!Arc::ptr_eq(&retired2, &current2));

    super::super::SharedGlobals::mark_display_dead(key2);
    drop(host2);
    drop(current2);
    drop(retired2);
    server_thread2.join().unwrap();
    Ok(())
}
