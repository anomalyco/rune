use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::fonts::aliases::FamilyAliases;
use crate::fonts::blob::FontBlob;
use crate::fonts::collection::FontCollection;

use super::LoadedFiles;
use super::super::async_load::{AsyncFallbacks, FallbackResult, Inbox, UnresolvedFlag};

const INTER_REGULAR: &[u8] = include_bytes!("../../../assets/Inter-Regular.ttf");
const PLEX_MONO: &[u8] = include_bytes!("../../../assets/IBMPlexMono-Regular.ttf");

fn assert_send_sync<T: Send + Sync>() {}

#[test]
fn private_and_shared_dedup_and_cached_family_ids_coherence() {
    let empty_shared_arc = LoadedFiles::new().family_ids_arc();
    for shared_mode in [false, true] {
        let mut collection = FontCollection::new();
        let mut aliases = FamilyAliases::default();
        let inter_id = collection.register_fonts(FontBlob::from_static(INTER_REGULAR), None)[0].0;
        let plex_id = collection.register_fonts(FontBlob::from_static(PLEX_MONO), None)[0].0;
        assert!(inter_id < plex_id);

        let mut loaded = if shared_mode { LoadedFiles::new_shared() } else { LoadedFiles::new() };
        let mut cache = (0u64, 0usize, None);
        assert!(loaded.is_empty());
        assert_eq!(loaded.len(), 0);
        assert_eq!(loaded.registered_len(), 0);
        assert_eq!(loaded.private_heap_bytes(), 0);
        assert_eq!(loaded.shared_heap_bytes(), 0);
        assert!(loaded.family_ids().is_empty());
        assert!(loaded.family_ids_cached(&mut cache).is_empty());
        assert!(Arc::ptr_eq(&loaded.family_ids_arc(), &empty_shared_arc));

        // Insert higher ID first so `family_ids*` must sort rather than preserve insert order.
        let first = loaded.load_preloaded(
            &mut collection,
            &mut aliases,
            [(PathBuf::from("plex.ttf"), FontBlob::from_static(PLEX_MONO))],
        );
        assert_eq!(first, vec![plex_id]);
        assert!(!loaded.is_empty());
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded.registered_len(), 1);
        assert!(loaded.contains_key(Path::new("plex.ttf")));
        assert_eq!(loaded.family_ids_cached(&mut cache), &[plex_id]);

        let mut writer = if shared_mode { loaded.clone() } else { LoadedFiles::new() };
        let second_target = if shared_mode { &mut writer } else { &mut loaded };
        let second = second_target.load_preloaded(
            &mut collection,
            &mut aliases,
            [(PathBuf::from("inter.ttf"), FontBlob::from_static(INTER_REGULAR))],
        );
        assert_eq!(second, vec![inter_id]);
        assert_eq!(loaded.len(), 2);
        assert_eq!(loaded.registered_len(), 2);
        assert_eq!(loaded.family_ids(), vec![inter_id, plex_id]);
        assert_eq!(loaded.family_ids_cached(&mut cache), &[inter_id, plex_id]);

        let cached_arc = loaded.family_ids_arc();
        let batch = loaded.load_preloaded(
            &mut collection,
            &mut aliases,
            [
                (PathBuf::from("plex.ttf"), FontBlob::from_static(PLEX_MONO)),
                (PathBuf::from("inter-copy.ttf"), FontBlob::from_static(INTER_REGULAR)),
                (PathBuf::from("plex.ttf"), FontBlob::from_static(PLEX_MONO)),
            ],
        );
        assert_eq!(batch, vec![plex_id, inter_id]);
        assert_eq!(loaded.len(), 3);
        assert_eq!(loaded.registered_len(), 3);
        assert_eq!(loaded.family_ids(), vec![inter_id, plex_id]);
        assert!(Arc::ptr_eq(&loaded.family_ids_arc(), &cached_arc));
        assert_eq!(loaded.family_ids_cached(&mut cache), &[inter_id, plex_id]);

        let empty_iter = loaded.load_files(&mut collection, &mut aliases, std::iter::empty());
        assert!(empty_iter.is_empty());
        assert_eq!(loaded.len(), 3);

        if shared_mode {
            assert!(loaded.is_shared_with(&writer));
            assert!(!loaded.is_shared_with(&LoadedFiles::new_shared()));
            assert!(!loaded.is_shared_with(&LoadedFiles::new()));
            assert_eq!(loaded.private_heap_bytes(), 0);
            assert!(loaded.shared_heap_bytes() > 0);
        } else {
            assert!(!loaded.is_shared_with(&loaded.clone()));
            assert!(loaded.private_heap_bytes() > 0);
            assert_eq!(loaded.shared_heap_bytes(), 0);
        }
    }

    // Reusing one caller cache across distinct shared tables of equal length refreshes cleanly.
    let mut collection = FontCollection::new();
    let mut aliases = FamilyAliases::default();
    let mut table_a = LoadedFiles::new_shared();
    let mut table_b = LoadedFiles::new_shared();
    let id_a = table_a.load_preloaded(
        &mut collection,
        &mut aliases,
        [(PathBuf::from("a.ttf"), FontBlob::from_static(INTER_REGULAR))],
    )[0];
    let id_b = table_b.load_preloaded(
        &mut collection,
        &mut aliases,
        [(PathBuf::from("b.ttf"), FontBlob::from_static(PLEX_MONO))],
    )[0];
    assert_ne!(id_a, id_b);
    let mut cache = (0u64, 0usize, None);
    assert_eq!(table_a.family_ids_cached(&mut cache), &[id_a]);
    assert_eq!(table_b.family_ids_cached(&mut cache), &[id_b]);
}

#[test]
fn empty_and_invalid_blobs_record_paths_without_counting_as_registered() {
    for shared_mode in [false, true] {
        let mut collection = FontCollection::new();
        let mut aliases = FamilyAliases::default();
        let mut loaded = if shared_mode { LoadedFiles::new_shared() } else { LoadedFiles::new() };
        let mut cache = (0u64, 0usize, None);

        let added = loaded.load_preloaded(
            &mut collection,
            &mut aliases,
            [
                (PathBuf::from("empty.ttf"), FontBlob::from_static(&[])),
                (PathBuf::from("invalid.ttf"), FontBlob::from_static(b"not-a-font")),
            ],
        );
        assert!(added.is_empty());
        assert!(!loaded.is_empty());
        assert_eq!(loaded.len(), 2);
        assert_eq!(loaded.registered_len(), 0);
        assert!(loaded.contains_key(Path::new("empty.ttf")));
        assert!(loaded.contains_key(Path::new("invalid.ttf")));
        assert!(loaded.family_ids().is_empty());
        assert!(loaded.family_ids_cached(&mut cache).is_empty());

        // An already-recorded path stays cached as empty and does not re-register on retry.
        let retry = loaded.load_preloaded(
            &mut collection,
            &mut aliases,
            [(PathBuf::from("empty.ttf"), FontBlob::from_static(INTER_REGULAR))],
        );
        assert!(retry.is_empty());
        assert_eq!(loaded.len(), 2);
        assert_eq!(loaded.registered_len(), 0);

        let valid = loaded.load_preloaded(
            &mut collection,
            &mut aliases,
            [(PathBuf::from("valid.ttf"), FontBlob::from_static(INTER_REGULAR))],
        );
        assert_eq!(valid.len(), 1);
        assert_eq!(loaded.len(), 3);
        assert_eq!(loaded.registered_len(), 1);
        assert_eq!(loaded.family_ids(), valid);
        assert_eq!(loaded.family_ids_cached(&mut cache), valid.as_slice());
    }
}

#[test]
fn defaults_auto_traits_and_inbox_ready_drain_cycle() {
    assert_send_sync::<LoadedFiles>();
    assert_send_sync::<Inbox>();
    assert!(matches!(UnresolvedFlag::default(), UnresolvedFlag::No));

    let def = LoadedFiles::default();
    assert!(def.is_empty());
    assert_eq!(def.len(), 0);
    assert_eq!(def.registered_len(), 0);

    let mut async_fb = AsyncFallbacks::default();
    assert!(async_fb.inbox.is_none());
    assert!(!async_fb.is_ready());
    assert!(async_fb.drain_ready().is_empty());

    let wakes = Arc::new(AtomicUsize::new(0));
    let wakes_cb = Arc::clone(&wakes);
    async_fb.set_waker(Some(Arc::new(move || {
        wakes_cb.fetch_add(1, Ordering::Relaxed);
    })));
    assert!(async_fb.inbox.is_some());
    assert!(!async_fb.is_ready());
    assert!(async_fb.drain_ready().is_empty());

    async_fb.push_for_test(FallbackResult::Math { entries: Vec::new() });
    async_fb.push_unresolved_for_test(FallbackResult::SystemMono {
        preferred_family: None,
        entries: Vec::new(),
    });
    assert!(async_fb.is_ready());
    assert_eq!(wakes.load(Ordering::Relaxed), 2);

    let drained = async_fb.drain_ready();
    assert_eq!(drained.len(), 2);
    assert!(matches!(drained[0], FallbackResult::Math { .. }));
    assert!(matches!(drained[1], FallbackResult::SystemMono { .. }));
    assert!(!async_fb.is_ready());
    assert!(async_fb.drain_ready().is_empty());
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn inbox_drain_accounts_for_unresolved_flags_and_promotions() {
    use super::super::async_load::{FallbackJob, PendingJobKey};

    let mut async_fb = AsyncFallbacks::default();
    async_fb.defer_jobs_for_test = true;

    assert!(async_fb.enqueue(FallbackJob::Math));
    assert!(async_fb.enqueue_with_unresolved(FallbackJob::SystemMono, true));
    assert!(async_fb.enqueue(FallbackJob::Script {
        index: 0,
        sample: 'a',
        locale: None,
        also_mono_scripts: false,
    }));
    assert!(async_fb.enqueue(FallbackJob::Script {
        index: 1,
        sample: 'b',
        locale: None,
        also_mono_scripts: false,
    }));
    assert_eq!(async_fb.pending_jobs(), 4);
    assert_eq!(async_fb.unresolved_jobs(), 1);

    // Promote `Script(0)` twice; only the first transition increments `unresolved_jobs`.
    assert!(async_fb.has_unpromoted(PendingJobKey::Script(0)));
    assert!(async_fb.promote_unresolved(PendingJobKey::Script(0)));
    assert!(!async_fb.has_unpromoted(PendingJobKey::Script(0)));
    assert!(async_fb.promote_unresolved(PendingJobKey::Script(0)));
    assert_eq!(async_fb.unresolved_jobs(), 2);

    // Draining `No` and unpromoted `Promotable(false)` leaves both unresolved counts intact.
    async_fb.push_for_test(FallbackResult::Math { entries: Vec::new() });
    async_fb.push_for_test(FallbackResult::Script {
        index: 1,
        entries: Vec::new(),
        mono_entries: None,
    });
    assert_eq!(async_fb.drain_ready().len(), 2);
    assert_eq!(async_fb.pending_jobs(), 2);
    assert_eq!(async_fb.unresolved_jobs(), 2);

    // Draining promoted `Promotable(true)` and `Yes` decrements `unresolved_jobs` to zero.
    async_fb.push_for_test(FallbackResult::Script {
        index: 0,
        entries: Vec::new(),
        mono_entries: None,
    });
    assert_eq!(async_fb.drain_ready().len(), 1);
    assert_eq!(async_fb.pending_jobs(), 1);
    assert_eq!(async_fb.unresolved_jobs(), 1);

    async_fb.push_unresolved_for_test(FallbackResult::SystemMono {
        preferred_family: None,
        entries: Vec::new(),
    });
    assert_eq!(async_fb.drain_ready().len(), 1);
    assert_eq!(async_fb.pending_jobs(), 0);
    assert_eq!(async_fb.unresolved_jobs(), 0);
    assert!(!async_fb.has_unresolved_pending());

    // Promoting an item already queued inside `Inbox` is still counted when drained.
    assert!(async_fb.enqueue(FallbackJob::Script {
        index: 2,
        sample: 'c',
        locale: None,
        also_mono_scripts: false,
    }));
    async_fb.push_for_test(FallbackResult::Script {
        index: 2,
        entries: Vec::new(),
        mono_entries: None,
    });
    assert!(async_fb.is_ready());
    assert!(async_fb.promote_unresolved(PendingJobKey::Script(2)));
    assert_eq!(async_fb.unresolved_jobs(), 1);
    assert_eq!(async_fb.drain_ready().len(), 1);
    assert_eq!(async_fb.pending_jobs(), 0);
    assert_eq!(async_fb.unresolved_jobs(), 0);
    assert!(!async_fb.is_ready());
}
