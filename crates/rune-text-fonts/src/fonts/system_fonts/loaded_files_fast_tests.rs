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

#[cfg(unix)]
struct TempDirGuard(PathBuf);

#[cfg(unix)]
impl TempDirGuard {
    fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("rune-inode-dedup-{tag}-{}", std::process::id()));
        drop(std::fs::remove_dir_all(&dir));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        Self(dir)
    }
}

#[cfg(unix)]
impl Drop for TempDirGuard {
    fn drop(&mut self) {
        drop(std::fs::remove_dir_all(&self.0));
    }
}

#[cfg(unix)]
fn pack_ttc(sfnts: &[&[u8]]) -> Vec<u8> {
    let header_len = 12 + sfnts.len() * 4;
    let mut out = vec![0u8; header_len];
    out[0..4].copy_from_slice(b"ttcf");
    out[4..6].copy_from_slice(&1u16.to_be_bytes());
    out[6..8].copy_from_slice(&0u16.to_be_bytes());
    out[8..12].copy_from_slice(&(sfnts.len() as u32).to_be_bytes());
    for (idx, sfnt) in sfnts.iter().enumerate() {
        let pad = (4 - (out.len() % 4)) % 4;
        out.resize(out.len() + pad, 0);
        let base = out.len();
        let off_pos = 12 + idx * 4;
        out[off_pos..off_pos + 4].copy_from_slice(&(base as u32).to_be_bytes());
        out.extend_from_slice(sfnt);
        let num_tables = usize::from(u16::from_be_bytes([sfnt[4], sfnt[5]]));
        for t in 0..num_tables {
            let rec_off = base + 12 + t * 16 + 8;
            let orig = u32::from_be_bytes([
                out[rec_off],
                out[rec_off + 1],
                out[rec_off + 2],
                out[rec_off + 3],
            ]);
            out[rec_off..rec_off + 4].copy_from_slice(&(orig + base as u32).to_be_bytes());
        }
    }
    out
}

#[cfg(unix)]
#[test]
fn dedup_paths_by_inode_collapses_links_and_keeps_distinct_or_unstatable_paths() {
    use super::dedup_paths_by_inode;

    let mut empty: Vec<PathBuf> = Vec::new();
    dedup_paths_by_inode(&mut empty);
    assert!(empty.is_empty());

    let mut single = vec![PathBuf::from("/nonexistent/single.ttf")];
    dedup_paths_by_inode(&mut single);
    assert_eq!(single, vec![PathBuf::from("/nonexistent/single.ttf")]);

    let tmp = TempDirGuard::new("paths");
    let orig = tmp.0.join("orig.ttf");
    let hard = tmp.0.join("hard.ttf");
    let sym = tmp.0.join("sym.ttf");
    let copy = tmp.0.join("copy.ttf");
    let missing_a = tmp.0.join("missing-a.ttf");
    let missing_b = tmp.0.join("missing-b.ttf");
    let broken = tmp.0.join("broken.ttf");

    std::fs::write(&orig, b"font-bytes").expect("write orig");
    std::fs::hard_link(&orig, &hard).expect("hard link");
    std::os::unix::fs::symlink(&orig, &sym).expect("symlink");
    std::fs::write(&copy, b"font-bytes").expect("write copy");
    std::os::unix::fs::symlink(&missing_a, &broken).expect("broken symlink");

    let mut paths = vec![
        orig.clone(),
        hard,
        sym,
        copy.clone(),
        missing_a.clone(),
        missing_b.clone(),
        missing_a.clone(),
        broken.clone(),
    ];
    dedup_paths_by_inode(&mut paths);
    assert_eq!(paths, vec![orig, copy, missing_a, missing_b, broken]);
}

#[cfg(unix)]
#[test]
fn load_files_dedups_hardlink_and_symlink_while_preserving_ttc_face_indices() {
    use super::super::blobs;

    const INTER_SEMIBOLD: &[u8] = include_bytes!("../../../assets/Inter-SemiBold.ttf");

    let _rest_lock = super::super::lock_rest_tests();
    if !super::super::system_fonts_enabled() {
        return;
    }

    let ttc = pack_ttc(&[INTER_REGULAR, INTER_SEMIBOLD]);
    let tmp = TempDirGuard::new("ttc");

    for shared_mode in [false, true] {
        let sub = tmp.0.join(if shared_mode { "shared" } else { "private" });
        let dir_a = sub.join("a");
        let dir_b = sub.join("b");
        let dir_c = sub.join("c");
        std::fs::create_dir_all(&dir_a).expect("create dir a");
        std::fs::create_dir_all(&dir_b).expect("create dir b");
        std::fs::create_dir_all(&dir_c).expect("create dir c");

        let orig = dir_a.join("inter.ttc");
        let hard = dir_b.join("inter.ttc");
        let sym = dir_c.join("inter.ttc");
        std::fs::write(&orig, &ttc).expect("write ttc");
        std::fs::hard_link(&orig, &hard).expect("hard link ttc");
        std::os::unix::fs::symlink(&orig, &sym).expect("symlink ttc");

        let mut collection = FontCollection::new();
        let mut aliases = FamilyAliases::default();
        let mut loaded = if shared_mode { LoadedFiles::new_shared() } else { LoadedFiles::new() };

        let before = blobs::test_load_calls();
        let ids = loaded.load_files(
            &mut collection,
            &mut aliases,
            [orig.clone(), hard.clone(), sym.clone()],
        );
        assert_eq!(blobs::test_load_calls(), before + 1, "inode aliases must map only once");
        assert!(blobs::try_cached_blob(&orig).is_some_and(|b| b.is_some()));
        assert!(blobs::try_cached_blob(&hard).is_none());
        assert!(blobs::try_cached_blob(&sym).is_none());
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded.registered_len(), 1);
        assert_eq!(ids.len(), 1);

        let family = collection.family(ids[0]).expect("registered Inter family");
        let faces = family.fonts();
        assert_eq!(faces.len(), 2, "both TTC face indices must be registered exactly once");
        let mut indices: Vec<u32> = faces.iter().map(|f| f.index()).collect();
        indices.sort_unstable();
        assert_eq!(indices, vec![0, 1]);
        assert_eq!(faces[0].blob().id(), faces[1].blob().id());
    }
}
