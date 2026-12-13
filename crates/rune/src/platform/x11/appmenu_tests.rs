use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::{AppMenuAtoms, X11AppMenuState};
use crate::platform::x11::query::{QueryCache, QueryOutcome};

#[test]
fn rejects_zero_xid_and_empty_address_fields() {
    assert!(X11AppMenuState::new(0).is_none());

    let mut state = X11AppMenuState::new(0x0040_0001).expect("valid XID");
    assert_eq!(state.window_id(), 0x0040_0001);
    assert_eq!(state.announced(), None);

    let writes = AtomicUsize::new(0);
    assert!(!state.set_address_with("", "/MenuBar/1", |_, _, _| {
        writes.fetch_add(1, Ordering::Relaxed);
        true
    }));
    assert!(!state.set_address_with(":1.10", "", |_, _, _| {
        writes.fetch_add(1, Ordering::Relaxed);
        true
    }));
    assert_eq!(writes.load(Ordering::Relaxed), 0);
    assert_eq!(state.announced(), None);
}

#[test]
fn deduplicates_identical_writes_and_clears_idempotently() {
    let mut state = X11AppMenuState::new(0x1234).unwrap();
    let mut wrote: Vec<(u32, String, String)> = Vec::new();
    let mut deleted: Vec<u32> = Vec::new();

    // Clearing before any announcement is a no-op.
    state.clear_with(|xid| deleted.push(xid));
    assert!(deleted.is_empty());

    // Failed write does not cache the address.
    assert!(!state.set_address_with(":1.1", "/MenuBar/1", |_, _, _| false));
    assert_eq!(state.announced(), None);

    // First successful write records and caches; duplicate is skipped.
    assert!(state.set_address_with(":1.1", "/MenuBar/1", |xid, s, p| {
        wrote.push((xid, s.to_owned(), p.to_owned()));
        true
    }));
    assert!(state.set_address_with(":1.1", "/MenuBar/1", |xid, s, p| {
        wrote.push((xid, s.to_owned(), p.to_owned()));
        true
    }));
    assert_eq!(wrote.len(), 1);
    assert_eq!(state.announced(), Some((":1.1", "/MenuBar/1")));

    // Changing object path triggers a write.
    assert!(state.set_address_with(":1.1", "/MenuBar/2", |xid, s, p| {
        wrote.push((xid, s.to_owned(), p.to_owned()));
        true
    }));
    assert_eq!(wrote.len(), 2);

    // Clear deletes once and is idempotent.
    state.clear_with(|xid| deleted.push(xid));
    state.clear_with(|xid| deleted.push(xid));
    assert_eq!(deleted, vec![0x1234]);
    assert_eq!(state.announced(), None);

    // Re-announcing after clear writes again.
    assert!(state.set_address_with(":1.1", "/MenuBar/2", |xid, s, p| {
        wrote.push((xid, s.to_owned(), p.to_owned()));
        true
    }));
    assert_eq!(wrote.len(), 3);
}

#[test]
fn appmenu_atoms_validation_and_query_cache_reconnect_resets_atoms() {
    assert!(!AppMenuAtoms::default().is_valid());
    assert!(!AppMenuAtoms { service_name: 1, object_path: 2, utf8_string: 0 }.is_valid());
    assert!(AppMenuAtoms { service_name: 1, object_path: 2, utf8_string: 3 }.is_valid());

    struct FakeConn {
        generation: u32,
        atoms: OnceLock<AppMenuAtoms>,
    }

    let cache: QueryCache<FakeConn> = QueryCache::new();
    let next_gen = AtomicUsize::new(1);
    let connect = || {
        let g = next_gen.fetch_add(1, Ordering::Relaxed) as u32;
        Some(FakeConn { generation: g, atoms: OnceLock::new() })
    };

    // First connection interns and caches generation-1 atoms.
    let first = cache
        .query(connect, |c| {
            let atoms = *c.atoms.get_or_init(|| AppMenuAtoms {
                service_name: c.generation * 10 + 1,
                object_path: c.generation * 10 + 2,
                utf8_string: c.generation * 10 + 3,
            });
            QueryOutcome::Answer(atoms)
        })
        .unwrap();
    assert_eq!(first.service_name, 11);

    // A transport disconnect drops generation 1 (and its cached atoms) and reconnects cleanly.
    let mut disconnected_once = false;
    let second = cache
        .query(connect, |c| {
            if !disconnected_once {
                disconnected_once = true;
                return QueryOutcome::Disconnected;
            }
            assert!(
                c.atoms.get().is_none(),
                "freshly reconnected X11Connection must not carry stale cached atoms"
            );
            let atoms = *c.atoms.get_or_init(|| AppMenuAtoms {
                service_name: c.generation * 10 + 1,
                object_path: c.generation * 10 + 2,
                utf8_string: c.generation * 10 + 3,
            });
            QueryOutcome::Answer(atoms)
        })
        .unwrap();
    assert_eq!(second.service_name, 21);
}