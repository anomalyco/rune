use std::path::PathBuf;
use std::sync::{Arc, Barrier};

use crate::fonts::blob::FontBlob as Blob;
use crate::fonts::locale::{FallbackKey, Script};
use rune_core::tok::Family;

use crate::fonts::shared_fonts::SharedDefaultFonts;
use crate::TextSystem;
use crate::fonts_tests::system_fonts::tests::make_test_font;

const PLEX: &[u8] = include_bytes!("../../../rune/assets/IBMPlexMono-Regular.ttf");

fn bundled_font(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../rune/assets").join(name)
}

/// Builds a minimal TTF with a custom English canonical family name (ID 1) and an additional
/// localized family name (ID 1, zh-CN `0x0804`), reusing `make_test_font`'s glyph/cmap tables.
fn make_localized_font(canonical: &str, localized: &str) -> Vec<u8> {
    let base = make_test_font(canonical, &['A', '测'], false);
    // Patch the `name` table in the synthetic font to add a zh-CN (0x0804) ID 1 record.
    // `make_test_font` emits standard sfnt tables; rebuilding a clean `name` table keeps the
    // test self-contained without depending on private helpers in `aliases_tests.rs`.
    let be16 = |b: &[u8], off: usize| u16::from_be_bytes([b[off], b[off + 1]]);
    let be32 = |b: &[u8], off: usize| u32::from_be_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]]);
    let num_tables = be16(&base, 4) as usize;
    let mut tables: Vec<([u8; 4], Vec<u8>)> = Vec::with_capacity(num_tables);
    for i in 0..num_tables {
        let rec = 12 + i * 16;
        let tag: [u8; 4] = base[rec..rec + 4].try_into().unwrap();
        let off = be32(&base, rec + 8) as usize;
        let len = be32(&base, rec + 12) as usize;
        let data = if &tag == b"name" {
            let mut entries: Vec<(u16, u16, u16, u16, Vec<u8>)> = Vec::new();
            let encode = |s: &str| -> Vec<u8> {
                s.encode_utf16().flat_map(u16::to_be_bytes).collect()
            };
            entries.push((3, 1, 0x0409, 1, encode(canonical)));
            entries.push((3, 1, 0x0409, 2, encode("Regular")));
            entries.push((3, 1, 0x0409, 4, encode(canonical)));
            entries.push((3, 1, 0x0409, 6, encode(&canonical.replace(' ', ""))));
            entries.push((3, 1, 0x0804, 1, encode(localized)));
            let mut name_tbl = Vec::new();
            let header_len = 6 + entries.len() * 12;
            name_tbl.extend_from_slice(&0u16.to_be_bytes());
            name_tbl.extend_from_slice(&(entries.len() as u16).to_be_bytes());
            name_tbl.extend_from_slice(&(header_len as u16).to_be_bytes());
            let mut storage = Vec::new();
            for (plat, enc, lang, nid, bytes) in entries {
                let soff = storage.len() as u16;
                storage.extend_from_slice(&bytes);
                for v in [plat, enc, lang, nid, bytes.len() as u16, soff] {
                    name_tbl.extend_from_slice(&v.to_be_bytes());
                }
            }
            name_tbl.extend_from_slice(&storage);
            name_tbl
        } else {
            base[off..off + len].to_vec()
        };
        tables.push((tag, data));
    }
    let mut out = Vec::new();
    out.extend_from_slice(&0x0001_0000u32.to_be_bytes());
    out.extend_from_slice(&(tables.len() as u16).to_be_bytes());
    out.extend_from_slice(&[0u8; 6]);
    let mut offset = (12 + tables.len() * 16) as u32;
    for (tag, data) in &tables {
        out.extend_from_slice(tag);
        out.extend_from_slice(&0u32.to_be_bytes());
        out.extend_from_slice(&offset.to_be_bytes());
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        offset += (data.len() as u32).div_ceil(4) * 4;
    }
    for (_, data) in &tables {
        out.extend_from_slice(data);
        out.resize(out.len().div_ceil(4) * 4, 0);
    }
    out
}

#[test]
fn shared_default_reuses_collection_source_cache_loaded_files_and_aliases() {
    let shared = SharedDefaultFonts::new();
    let mut w1 = TextSystem::new_with_shared_default(&shared, ("Inter", "ui-monospace"));
    let mut w2 = TextSystem::new_with_shared_default(&shared, ("Inter", "ui-monospace"));

    assert!(w1.font_state.font_files.is_shared_with(&w2.font_state.font_files));
    assert!(w1.font_state.family_aliases.is_shared_with(&w2.font_state.family_aliases));
    assert!(w1.font_state.font_files.is_empty());
    assert!(w2.font_state.font_files.is_empty());

    let inter_w1 = w1.font_state.fonts.family_id("Inter").expect("Inter registered in w1");
    let inter_w2 = w2.font_state.fonts.family_id("Inter").expect("Inter registered in w2");
    assert_eq!(inter_w1, inter_w2);

    // Loading a system font file in w1 makes it immediately visible in w2 and never duplicates
    // faces when w2 requests the same path.
    let plex_path = bundled_font("IBMPlexMono-Regular.ttf");
    w1.add_symbol_files(vec![plex_path.clone()]);
    assert_eq!(w1.font_state.font_files.len(), 1);
    assert_eq!(w2.font_state.font_files.len(), 1);
    assert!(w2.font_state.font_files.contains_key(&plex_path));

    let plex_id = w2
        .font_state.fonts
        .family_id("IBM Plex Mono")
        .expect("w2 must see family registered by w1 through shared Collection");
    let faces_after_w1 = w2.font_state.fonts.family(plex_id).unwrap().fonts().len();
    assert_eq!(faces_after_w1, 1);

    w2.add_symbol_files(vec![plex_path.clone()]);
    let faces_after_w2 = w2.font_state.fonts.family(plex_id).unwrap().fonts().len();
    assert_eq!(faces_after_w2, 1, "shared LoadedFiles must prevent duplicate face registration");

    // Shared FontCollection shares the exact same FontBlob across sibling TextSystems.
    let b1 = w1.font_state.fonts.family(plex_id).unwrap().fonts()[0].blob().clone();
    let b2 = w2.font_state.fonts.family(plex_id).unwrap().fonts()[0].blob().clone();
    assert_eq!(b1.id(), b2.id(), "shared FontCollection must reuse the same mapped FontBlob across TextSystems");
}

#[test]
fn custom_fonts_and_empty_stay_isolated_from_shared_default() {
    let shared = SharedDefaultFonts::new();
    let mut w1 = TextSystem::new_with_shared_default(&shared, ("Inter", "ui-monospace"));
    let mut custom = TextSystem::new_local(&[PLEX], ("IBM Plex Mono", "IBM Plex Mono"));
    let empty = TextSystem::empty();

    assert!(!w1.font_state.font_files.is_shared_with(&custom.font_state.font_files));
    assert!(!w1.font_state.font_files.is_shared_with(&empty.font_state.font_files));
    assert!(!w1.font_state.family_aliases.is_shared_with(&custom.font_state.family_aliases));
    assert!(!w1.font_state.family_aliases.is_shared_with(&empty.font_state.family_aliases));

    let plex_path = bundled_font("IBMPlexMono-Regular.ttf");
    w1.add_symbol_files(vec![plex_path]);
    assert!(empty.font_state.font_files.is_empty());
    assert!(custom.font_state.font_files.is_empty());
    assert!(empty.font_state.fonts.family_id("IBM Plex Mono").is_none());

    // Registering a custom synthetic font in `custom` must not leak into `w1`.
    let custom_blob = Blob::from_vec(make_test_font("Isolated Custom Font", &['A'], false));
    custom.font_state.fonts.register_fonts(custom_blob, None);
    assert!(custom.font_state.fonts.family_id("Isolated Custom Font").is_some());
    assert!(w1.font_state.fonts.family_id("Isolated Custom Font").is_none());
}

#[test]
fn shared_localized_aliases_resolve_in_sibling_window_without_reregistering() {
    let shared = SharedDefaultFonts::new();
    let mut w1 = TextSystem::new_with_shared_default(&shared, ("Inter", "ui-monospace"));
    let mut w2 = TextSystem::new_with_shared_default(&shared, ("Inter", "ui-monospace"));

    let blob = Blob::from_vec(make_localized_font("Starlight Shared", "星光共享"));
    let path = PathBuf::from("synthetic-starlight-shared.ttf");
    w1.add_symbol_entries(vec![(path.clone(), blob.clone())]);

    let id = w2
        .font_state.family_aliases
        .resolve_id(&w2.font_state.fonts, "星光共享")
        .expect("w2 must resolve localized alias recorded by w1");
    assert_eq!(w2.font_state.fonts.family_name(id).as_deref(), Some("Starlight Shared"));
    assert_eq!(w2.resolved_family(Family::Named("星光共享")).as_deref(), Some("Starlight Shared"));

    // Repeating preloaded registration in w2 hits LoadedFiles and must not duplicate faces.
    w2.add_symbol_entries(vec![(path, blob)]);
    assert_eq!(w2.font_state.fonts.family(id).unwrap().fonts().len(), 1);
}

#[test]
fn concurrent_shared_file_loading_registers_each_face_once() {
    let shared = Arc::new(SharedDefaultFonts::new());
    let plex_path = bundled_font("IBMPlexMono-Regular.ttf");
    let threads = 8;
    let barrier = Arc::new(Barrier::new(threads));

    let handles: Vec<_> = (0..threads)
        .map(|_| {
            let shared = Arc::clone(&shared);
            let path = plex_path.clone();
            let barrier = Arc::clone(&barrier);
            std::thread::spawn(move || {
                let mut ts = TextSystem::new_with_shared_default(&shared, ("Inter", "ui-monospace"));
                barrier.wait();
                ts.add_symbol_files(vec![path]);
                let id = ts.font_state.fonts.family_id("IBM Plex Mono").expect("loaded");
                (id, ts.font_state.font_files.len())
            })
        })
        .collect();

    let mut ids = Vec::new();
    for handle in handles {
        let (id, count) = handle.join().expect("worker thread panicked");
        assert_eq!(count, 1);
        ids.push(id);
    }
    let first_id = ids[0];
    assert!(ids.iter().all(|&id| id == first_id));

    let verify = TextSystem::new_with_shared_default(&shared, ("Inter", "ui-monospace"));
    assert_eq!(verify.font_state.font_files.len(), 1);
    assert_eq!(verify.font_state.font_files.family_ids(), vec![first_id]);
    assert_eq!(
        verify.font_state.fonts.family(first_id).unwrap().fonts().len(),
        1,
        "concurrent shared loads must register the font file exactly once"
    );
}

#[test]
fn shared_cjk_fallbacks_preserve_other_windows_languages() {
    let shared = SharedDefaultFonts::new();
    let mut w1 = TextSystem::new_with_shared_default(&shared, ("Inter", "ui-monospace"));
    let mut w2 = TextSystem::new_with_shared_default(&shared, ("Inter", "ui-monospace"));

    let yahei = Blob::from_vec(make_test_font("Microsoft YaHei Mock", &['中', '文'], false));
    let malgun = Blob::from_vec(make_test_font("Malgun Gothic Mock", &['한', '글'], false));

    assert!(w1.register_cjk_entries(vec![(PathBuf::from("mock-yahei.ttf"), yahei)]));
    let yahei_id = w1.font_state.fonts.family_id("Microsoft YaHei Mock").unwrap();

    // Window 2 loads Korean CJK; it must merge with (not overwrite) Window 1's Chinese CJK.
    assert!(w2.register_cjk_entries(vec![(PathBuf::from("mock-malgun.ttf"), malgun)]));
    let malgun_id = w2.font_state.fonts.family_id("Malgun Gothic Mock").unwrap();

    let hani_w1: Vec<_> = w1
        .font_state.fonts
        .fallback_families(FallbackKey::new(Script::from_bytes(*b"Hani"), None));
    assert!(hani_w1.contains(&yahei_id), "w1 must keep YaHei in Hani fallbacks: {hani_w1:?}");
    assert!(hani_w1.contains(&malgun_id), "w1 must see Malgun merged into Hani fallbacks: {hani_w1:?}");

    // Switching families on w2 triggers `sync_cjk_fallbacks` and must not clear w1's CJK fallbacks.
    w2.apply_families("Inter", "Nonexistent Shared Mono");
    let hani_after: Vec<_> = w1
        .font_state.fonts
        .fallback_families(FallbackKey::new(Script::from_bytes(*b"Hani"), None));
    assert!(hani_after.contains(&yahei_id), "sync_cjk_fallbacks on w2 must preserve w1's CJK fallback");
    assert!(hani_after.contains(&malgun_id), "sync_cjk_fallbacks on w2 must preserve w2's CJK fallback");
}

#[test]
fn shared_script_fallbacks_do_not_duplicate_family_ids() {
    let shared = SharedDefaultFonts::new();
    let mut w1 = TextSystem::new_with_shared_default(&shared, ("Inter", "ui-monospace"));
    let mut w2 = TextSystem::new_with_shared_default(&shared, ("Inter", "ui-monospace"));

    let arab_index = crate::fonts::fallback::SCRIPT_FONTS
        .iter()
        .position(|s| s.script == b"Arab")
        .expect("Arab script entry");
    let blob = Blob::from_vec(make_test_font("Shared Arabic Mock", &['ا', 'ب'], false));
    let entry = (PathBuf::from("shared-arabic-mock.ttf"), blob);

    assert!(w1.register_script_entries(arab_index, vec![entry.clone()]));
    assert!(w2.register_script_entries(arab_index, vec![entry]));

    let arab_id = w1.font_state.fonts.family_id("Shared Arabic Mock").unwrap();
    let arab_list: Vec<_> = w1
        .font_state.fonts
        .fallback_families(FallbackKey::new(Script::from_bytes(*b"Arab"), None));
    let latn_list: Vec<_> = w1
        .font_state.fonts
        .fallback_families(FallbackKey::new(Script::from_bytes(*b"Latn"), None));
    assert_eq!(arab_list.iter().filter(|&&id| id == arab_id).count(), 1);
    assert_eq!(latn_list.iter().filter(|&&id| id == arab_id).count(), 1);
}

#[test]
fn shared_async_fallbacks_bump_text_epoch_on_every_window_without_duplicating_faces() {
    let shared = SharedDefaultFonts::new();
    let mut w1 = TextSystem::new_with_shared_default(&shared, ("Inter", "ui-monospace"));
    let mut w2 = TextSystem::new_with_shared_default(&shared, ("Inter", "ui-monospace"));

    let blob = Blob::from_vec(make_test_font("Async Shared Family", &['A', 'B'], false));
    let entry = (PathBuf::from("async-shared-family.ttf"), blob);

    w1.push_installed_family_for_test("Async Shared Family".into(), vec![entry.clone()]);
    w2.push_installed_family_for_test("Async Shared Family".into(), vec![entry]);

    let e1 = w1.text_epoch();
    let e2 = w2.text_epoch();
    assert!(w1.follow_async_fallbacks(), "w1 must apply its async fallback");
    assert!(w1.text_epoch() > e1, "w1 text_epoch must advance after async fallback");
    assert!(w2.follow_async_fallbacks(), "w2 must still drop_shaped even though w1 already loaded the file");
    assert!(w2.text_epoch() > e2, "w2 text_epoch must advance after async fallback");

    let id = w2.font_state.fonts.family_id("Async Shared Family").unwrap();
    assert_eq!(
        w2.font_state.fonts.family(id).unwrap().fonts().len(),
        1,
        "racing async fallback completions across windows must not duplicate faces"
    );
}

#[test]
fn shared_runtime_add_font_swaps_once_and_invalidates_every_window() {
    let shared = SharedDefaultFonts::new();
    let registry = crate::fonts::full_faces::TestFaceRegistry::new();
    let mut w1 = TextSystem::new_with_shared_default(&shared, ("Inter", "ui-monospace"));
    let mut w2 = TextSystem::new_with_shared_default(&shared, ("Inter", "ui-monospace"));

    let unique_name = "Runtime Shared MultiWindow Font 3380";
    let bytes = make_test_font(unique_name, &['X', 'Y'], false);
    let e1 = w1.text_epoch();
    let e2 = w2.text_epoch();

    let registered = registry.add_font(bytes);
    assert_eq!(registered, vec![unique_name.to_owned()]);
    assert!(registry.behind(&w1.font_state));
    assert!(registry.behind(&w2.font_state));

    assert!(registry.follow(&mut w1.font_state, (&w1.sans, &w1.mono)));
    w1.flush_font_effects();
    assert!(w1.text_epoch() > e1);
    assert!(!registry.behind(&w1.font_state));

    assert!(registry.follow(&mut w2.font_state, (&w2.sans, &w2.mono)));
    w2.flush_font_effects();
    assert!(w2.text_epoch() > e2);
    assert!(!registry.behind(&w2.font_state));

    // A third window opened from the same shared store after w1 swapped must also adopt
    // `own_families` without re-swapping or duplicating faces.
    let mut w3 = TextSystem::new_with_shared_default(&shared, ("Inter", "ui-monospace"));
    assert!(registry.behind(&w3.font_state));
    assert!(registry.follow(&mut w3.font_state, (&w3.sans, &w3.mono)));
    w3.flush_font_effects();
    assert!(!registry.behind(&w3.font_state));

    let id = w2.font_state.fonts.family_id(unique_name).expect("runtime font visible in w2");
    assert_eq!(
        w3.font_state.fonts.family(id).unwrap().fonts().len(),
        1,
        "shared runtime font swap must not duplicate faces across windows"
    );
    assert!(
        w1.font_state.fallbacks.own_families.contains(&id),
        "window performing shared swap must record family in fallbacks.own_families"
    );
    assert!(
        w2.font_state.fallbacks.own_families.contains(&id),
        "sibling window following shared swap must also record family in fallbacks.own_families"
    );
    assert!(
        w3.font_state.fallbacks.own_families.contains(&id),
        "newly opened window following shared swap must also record family in fallbacks.own_families"
    );
}

const INTER_REG: &[u8] = include_bytes!("../../../rune/assets/Inter-Regular.ttf");

#[test]
fn custom_font_cache_shares_collection_across_windows_and_isolates_distinct_sets() {
    let cache = crate::fonts::shared_fonts::CustomFontCache::new();
    let s1 = cache.get_or_init(&[PLEX]).expect("first custom set caches");
    let s2 = cache.get_or_init(&[PLEX]).expect("repeat custom set hits cache");
    assert!(Arc::ptr_eq(&s1, &s2));
    assert_eq!(cache.len(), 1);

    let mut w1 = TextSystem::new_with_shared_custom(&s1, ("IBM Plex Mono", "IBM Plex Mono"));
    let w2 = TextSystem::new_with_shared_custom(&s2, ("IBM Plex Mono", "IBM Plex Mono"));
    assert!(w1.font_state.font_files.is_shared_with(&w2.font_state.font_files));
    assert!(w1.font_state.family_aliases.is_shared_with(&w2.font_state.family_aliases));

    let plex_w1 = w1.font_state.fonts.family_id("IBM Plex Mono").expect("Plex in w1");
    let plex_w2 = w2.font_state.fonts.family_id("IBM Plex Mono").expect("Plex in w2");
    assert_eq!(plex_w1, plex_w2);
    assert_eq!(w1.font_state.fonts.family(plex_w1).unwrap().fonts().len(), 1);

    // Distinct custom set and reordered slices get separate shared stores isolated from `s1` and default.
    let s_pair = cache.get_or_init(&[PLEX, INTER_REG]).expect("pair caches");
    let s_rev = cache.get_or_init(&[INTER_REG, PLEX]).expect("reordered pair caches");
    assert!(!Arc::ptr_eq(&s1, &s_pair));
    assert!(!Arc::ptr_eq(&s_pair, &s_rev));
    assert_eq!(cache.len(), 3);

    let default_store = SharedDefaultFonts::new();
    let w_def = TextSystem::new_with_shared_default(&default_store, ("Inter", "ui-monospace"));
    let w_pair = TextSystem::new_with_shared_custom(&s_pair, ("Inter", "IBM Plex Mono"));
    assert!(!w1.font_state.font_files.is_shared_with(&w_pair.font_state.font_files));
    assert!(!w1.font_state.font_files.is_shared_with(&w_def.font_state.font_files));

    // Loading a font file in w1 propagates to w2 without leaking to w_pair or w_def.
    let inter_path = bundled_font("Inter-Medium.ttf");
    w1.add_symbol_files(vec![inter_path.clone()]);
    assert!(w2.font_state.font_files.contains_key(&inter_path));
    assert!(!w_pair.font_state.font_files.contains_key(&inter_path));
    assert!(!w_def.font_state.font_files.contains_key(&inter_path));
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    assert!(w_def.font_state.fonts.family_id("IBM Plex Mono").is_none());
}

#[test]
fn custom_font_cache_initializes_once_under_concurrent_first_access() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let cache = Arc::new(crate::fonts::shared_fonts::CustomFontCache::new());
    let builds = Arc::new(AtomicUsize::new(0));
    let threads = 8;
    let barrier = Arc::new(Barrier::new(threads));

    let handles: Vec<_> = (0..threads)
        .map(|_| {
            let cache = Arc::clone(&cache);
            let builds = Arc::clone(&builds);
            let barrier = Arc::clone(&barrier);
            std::thread::spawn(move || {
                barrier.wait();
                cache
                    .get_or_init_with(&[PLEX], || {
                        builds.fetch_add(1, Ordering::Relaxed);
                        SharedDefaultFonts::with_fonts(&[PLEX])
                    })
                    .expect("fits in cache")
            })
        })
        .collect();

    let stores: Vec<_> = handles.into_iter().map(|h| h.join().expect("worker")).collect();
    assert_eq!(builds.load(Ordering::Relaxed), 1, "font set must be parsed and registered once");
    assert_eq!(cache.len(), 1);
    for store in &stores[1..] {
        assert!(Arc::ptr_eq(&stores[0], store));
    }
}

#[test]
fn custom_font_cache_bounds_entries_at_max_custom_font_sets() {
    static DUMMY: [u8; 16] = [0; 16];
    let cache = crate::fonts::shared_fonts::CustomFontCache::new();
    let mut kept = Vec::new();
    for i in 0..crate::fonts::shared_fonts::MAX_CUSTOM_FONT_SETS {
        let slice: &'static [u8] = &DUMMY[i..i + 1];
        let store = cache.get_or_init_with(&[slice], || SharedDefaultFonts::with_fonts(&[PLEX]));
        kept.push(store.expect("within MAX_CUSTOM_FONT_SETS"));
    }
    assert_eq!(cache.len(), crate::fonts::shared_fonts::MAX_CUSTOM_FONT_SETS);

    // Distinct key past the bound returns None without evicting existing entries.
    let overflow: &'static [u8] = &DUMMY[crate::fonts::shared_fonts::MAX_CUSTOM_FONT_SETS..crate::fonts::shared_fonts::MAX_CUSTOM_FONT_SETS + 1];
    assert!(cache.get_or_init(&[overflow]).is_none());
    assert_eq!(cache.len(), crate::fonts::shared_fonts::MAX_CUSTOM_FONT_SETS);

    for (i, prev) in kept.iter().enumerate() {
        let slice: &'static [u8] = &DUMMY[i..i + 1];
        let hit = cache.get_or_init(&[slice]).expect("existing entry stays cached");
        assert!(Arc::ptr_eq(prev, &hit));
    }
}

#[test]
fn custom_font_cache_invalidates_when_face_weights_change_after_prewarm() {
    const INTER_MED: &[u8] = include_bytes!("../../../rune/assets/Inter-Medium.ttf");
    static OVERRIDES_A: [crate::FaceWeights; 1] = [crate::FaceWeights {
        family: "Inter",
        weight: 500.0,
        range: (450.0, 599.0),
    }];
    static OVERRIDES_B: [crate::FaceWeights; 1] = [crate::FaceWeights {
        family: "Inter",
        weight: 500.0,
        range: (450.0, 599.0),
    }];

    let cache = crate::fonts::shared_fonts::CustomFontCache::new();
    // 1. Prewarm runs before `App::init` calls `set_face_weights` -> registers native weight 500.
    let prewarmed = cache
        .get_or_init_for_weights(&[INTER_MED], &[], || {
            SharedDefaultFonts::with_fonts_and_weights(&[INTER_MED], &[])
        })
        .expect("prewarm caches under empty FaceWeights");
    let w_pre = TextSystem::new_with_shared_custom(&prewarmed, ("Inter", "Inter"));
    let pre_id = w_pre.font_state.fonts.family_id("Inter").expect("Inter in prewarmed store");
    assert_eq!(w_pre.font_state.fonts.family(pre_id).unwrap().fonts()[0].weight().value(), 500.0);

    // 2. `App::init` later declares `OVERRIDES_A`: cache must miss the stale prewarmed store and
    //    register a fresh store carrying the overridden weight 599.
    let overridden = cache
        .get_or_init_for_weights(&[INTER_MED], &OVERRIDES_A, || {
            SharedDefaultFonts::with_fonts_and_weights(&[INTER_MED], &OVERRIDES_A)
        })
        .expect("overridden FaceWeights caches separately");
    assert!(
        !Arc::ptr_eq(&prewarmed, &overridden),
        "changing FaceWeights after prewarm must not reuse the stale prewarmed store",
    );
    assert_eq!(cache.len(), 2);
    let w_ovr = TextSystem::new_with_shared_custom(&overridden, ("Inter", "Inter"));
    let ovr_id = w_ovr.font_state.fonts.family_id("Inter").expect("Inter in overridden store");
    assert_eq!(w_ovr.font_state.fonts.family(ovr_id).unwrap().fonts()[0].weight().value(), 599.0);

    // 3. Subsequent lookups with identical FaceWeights (same pointer or distinct slice with equal
    //    values) hit the cached overridden store in O(1) without rebuilding.
    let hit_same_ptr = cache
        .get_or_init_for_weights(&[INTER_MED], &OVERRIDES_A, || {
            panic!("repeat lookup with identical FaceWeights pointer must hit cache")
        })
        .expect("hit same ptr");
    assert!(Arc::ptr_eq(&overridden, &hit_same_ptr));

    let hit_same_val = cache
        .get_or_init_for_weights(&[INTER_MED], &OVERRIDES_B, || {
            panic!("repeat lookup with equal FaceWeights values must hit cache")
        })
        .expect("hit same value");
    assert!(Arc::ptr_eq(&overridden, &hit_same_val));
    assert_eq!(cache.len(), 2);
}
#[cfg(all(
    not(all(target_arch = "wasm32", target_os = "unknown")),
    any(test, feature = "embedded-sans"),
))]
#[test]
fn shared_default_fonts_registers_regular_only_on_boot_and_lazily_loads_medium_and_semibold() {
    use crate::fonts::default_fonts::{BUNDLED_INTER_FAMILY, BundledInterMask};
    use rune_core::tok::{Family, TextStyle};

    let shared = SharedDefaultFonts::new();
    assert_eq!(
        shared.state.bundled_inter_mask(),
        BundledInterMask::REGULAR_400,
        "SharedDefaultFonts::new must register only Regular400 on boot",
    );

    let mut w1 = TextSystem::new_with_shared_default(&shared, ("Inter", "ui-monospace"));
    let mut w2 = TextSystem::new_with_shared_default(&shared, ("Inter", "ui-monospace"));
    // Pure `ui-monospace` mono slot skips eager `load_installed` CSS parse.
    assert_eq!(w1.font_state.installed_list_parses, 1, "pure ui-monospace slot must skip eager load_installed");

    let with_named_mono =
        TextSystem::new_with_shared_default(&shared, ("Inter", "MissingMono, ui-monospace"));
    assert_eq!(
        with_named_mono.font_state.installed_list_parses, 2,
        "comma-separated mono list naming a family alongside ui-monospace must still run load_installed",
    );

    let inter_id = w1.font_state.fonts.family_id(BUNDLED_INTER_FAMILY).expect("Inter family");
    let weights_boot: Vec<f32> = w1
        .font_state.fonts
        .family(inter_id)
        .unwrap()
        .fonts()
        .iter()
        .map(|f| f.weight().value())
        .collect();
    assert_eq!(weights_boot, vec![400.0], "only Regular 400 registered on boot");

    let first_glyph_blob_id = |layout: &crate::BrokenParagraph| {
        layout
            .lines()
            .flat_map(|line| line.items())
            .find_map(|item| match item {
                crate::PositionedItem::GlyphRun(run) => Some(run.run().font().blob.id()),
                _ => None,
            })
            .expect("shaped glyph run")
    };

    // Shaping weight <= 425.0 must not inflate Medium 500 or SemiBold 600.
    let l400 = w1.layout_rich("Regular body text", &[], TextStyle::new(14.0, 400.0), 1.0, None);
    assert_eq!(first_glyph_blob_id(&l400), crate::fonts::default_fonts::native_inter_blob(0).id());
    assert_eq!(shared.state.bundled_inter_mask(), BundledInterMask::REGULAR_400);

    // First shape at weight 500.0 inflates & registers Medium 500 BEFORE glyph layout (0 flash).
    let l500 = w1.layout_rich("7300 items", &[], TextStyle::new(11.0, 500.0), 1.0, None);
    assert_eq!(first_glyph_blob_id(&l500), crate::fonts::default_fonts::native_inter_blob(1).id());
    assert_eq!(
        shared.state.bundled_inter_mask(),
        BundledInterMask::REGULAR_400.union(BundledInterMask::MEDIUM_500),
    );
    let f500 = w1.primary_font(Family::Sans, 500.0, false).expect("Medium 500 face");
    assert_eq!(f500.face.blob().id(), crate::fonts::default_fonts::native_inter_blob(1).id());

    // Sibling window shaping weight 600.0 inflates & registers SemiBold 600 BEFORE glyph layout.
    let l600 = w2.layout_rich("Shelf Bench", &[], TextStyle::new(14.5, 600.0), 1.0, None);
    assert_eq!(first_glyph_blob_id(&l600), crate::fonts::default_fonts::native_inter_blob(2).id());
    assert_eq!(shared.state.bundled_inter_mask(), BundledInterMask::ALL);
    let f600 = w2.primary_font(Family::Sans, 600.0, false).expect("SemiBold 600 face");
    assert_eq!(f600.face.blob().id(), crate::fonts::default_fonts::native_inter_blob(2).id());

    let mut weights_all: Vec<f32> = w1
        .font_state.fonts
        .family(inter_id)
        .unwrap()
        .fonts()
        .iter()
        .map(|f| f.weight().value())
        .collect();
    weights_all.sort_by(f32::total_cmp);
    assert_eq!(weights_all, vec![400.0, 500.0, 600.0]);
}

#[cfg(all(
    not(all(target_arch = "wasm32", target_os = "unknown")),
    any(test, feature = "embedded-sans"),
))]
#[test]
fn warm_remaining_bundled_inter_populates_all_weights_after_regular_publishes() {
    use crate::fonts::default_fonts::{BUNDLED_INTER_FAMILY, BundledInterMask};

    let shared = SharedDefaultFonts::new();
    assert_eq!(shared.state.bundled_inter_mask(), BundledInterMask::REGULAR_400);
    shared.warm_remaining_bundled_inter();
    assert_eq!(shared.state.bundled_inter_mask(), BundledInterMask::ALL);

    let ts = TextSystem::new_with_shared_default(&shared, ("Inter", "ui-monospace"));
    let inter_id = ts.font_state.fonts.family_id(BUNDLED_INTER_FAMILY).expect("Inter family");
    let mut weights: Vec<f32> = ts
        .font_state.fonts
        .family(inter_id)
        .unwrap()
        .fonts()
        .iter()
        .map(|f| f.weight().value())
        .collect();
    weights.sort_by(f32::total_cmp);
    assert_eq!(weights, vec![400.0, 500.0, 600.0]);
}

#[cfg(all(
    not(all(target_arch = "wasm32", target_os = "unknown")),
    any(test, feature = "embedded-sans"),
))]
#[test]
fn lazy_bundled_inter_matches_fully_warmed_css_weight_selection_across_all_weights() {
    use crate::fonts::default_fonts::BundledInterMask;
    use rune_core::tok::{Family, TextStyle};

    let first_glyph_blob_id = |layout: &crate::BrokenParagraph| {
        layout
            .lines()
            .flat_map(|line| line.items())
            .find_map(|item| match item {
                crate::PositionedItem::GlyphRun(run) => Some(run.run().font().blob.id()),
                _ => None,
            })
            .expect("shaped glyph run")
    };

    let warmed = SharedDefaultFonts::new();
    warmed.warm_remaining_bundled_inter();
    let mut ts_warm = TextSystem::new_with_shared_default(&warmed, ("Inter", "ui-monospace"));

    for weight in [100.0, 300.0, 400.0, 401.0, 425.0, 450.0, 500.0, 549.0, 550.0, 600.0, 700.0, 900.0] {
        let cold = SharedDefaultFonts::new();
        let mut ts_cold = TextSystem::new_with_shared_default(&cold, ("Inter", "ui-monospace"));

        let cold_layout = ts_cold.layout_rich("Shelf Bench", &[], TextStyle::new(14.0, weight), 1.0, None);
        let warm_layout = ts_warm.layout_rich("Shelf Bench", &[], TextStyle::new(14.0, weight), 1.0, None);
        assert_eq!(
            first_glyph_blob_id(&cold_layout),
            first_glyph_blob_id(&warm_layout),
            "cold lazy Inter glyph face at weight {weight} must match fully-warmed Inter identically",
        );
        let cold_primary = ts_cold.primary_font(Family::Sans, weight, false).expect("cold primary");
        let warm_primary = ts_warm.primary_font(Family::Sans, weight, false).expect("warm primary");
        assert_eq!(
            cold_primary.face.blob().id(),
            warm_primary.face.blob().id(),
            "cold lazy primary_font at weight {weight} must match fully-warmed Inter identically",
        );

        let mask = cold.state.bundled_inter_mask();
        if weight <= 400.0 {
            assert_eq!(mask, BundledInterMask::REGULAR_400, "weight {weight} stays Regular400-only");
        } else if weight <= 500.0 {
            assert_eq!(
                mask,
                BundledInterMask::REGULAR_400.union(BundledInterMask::MEDIUM_500),
                "weight {weight} inflates Medium500 without SemiBold600",
            );
        } else if weight >= 550.0 {
            assert_eq!(
                mask,
                BundledInterMask::REGULAR_400.union(BundledInterMask::SEMIBOLD_600),
                "weight {weight} inflates SemiBold600 without Medium500",
            );
        }
    }
}

#[test]
fn loaded_files_cached_family_ids_sorted_deduped_and_shared() {
    use crate::fonts::aliases::FamilyAliases;
    use crate::fonts::collection::FontCollection;
    use crate::fonts::system_fonts::LoadedFiles;

    for shared_mode in [false, true] {
        let mut collection = FontCollection::new();
        let mut aliases = FamilyAliases::default();
        let bytes_a = make_test_font("CacheOrderA", &['a'], false);
        let bytes_b = make_test_font("CacheOrderB", &['b'], false);
        let bytes_c = make_test_font("CacheOrderC", &['c'], false);

        // Pre-register in A < B < C order so inserting B before A exercises sorting.
        let fam_a = collection.register_fonts(Blob::from_vec(bytes_a.clone()), None)[0].0;
        let fam_b = collection.register_fonts(Blob::from_vec(bytes_b.clone()), None)[0].0;
        let fam_c = collection.register_fonts(Blob::from_vec(bytes_c.clone()), None)[0].0;
        assert!(fam_a < fam_b && fam_b < fam_c);

        let mut loaded = if shared_mode {
            LoadedFiles::new_shared()
        } else {
            LoadedFiles::new()
        };
        let mut cache = (0u64, 0usize, None);
        assert!(loaded.is_empty());
        assert!(loaded.family_ids().is_empty());
        assert!(loaded.family_ids_arc().is_empty());
        assert!(loaded.family_ids_cached(&mut cache).is_empty());

        let _ = loaded.load_preloaded(
            &mut collection,
            &mut aliases,
            [(PathBuf::from("b.ttf"), Blob::from_vec(bytes_b.clone()))],
        );
        assert_eq!(loaded.family_ids(), vec![fam_b]);
        assert_eq!(loaded.family_ids_cached(&mut cache), &[fam_b]);

        let _ = loaded.load_preloaded(
            &mut collection,
            &mut aliases,
            [(PathBuf::from("a.ttf"), Blob::from_vec(bytes_a.clone()))],
        );
        assert_eq!(loaded.family_ids(), vec![fam_a, fam_b]);
        assert_eq!(loaded.family_ids_cached(&mut cache), &[fam_a, fam_b]);

        let arc1 = loaded.family_ids_arc();
        let arc2 = loaded.family_ids_arc();
        assert!(Arc::ptr_eq(&arc1, &arc2));

        // Duplicate path and a second path mapping to the same family keep IDs deduplicated and
        // reuse the existing cached `Arc<[FamilyId]>`.
        let _ = loaded.load_preloaded(
            &mut collection,
            &mut aliases,
            [
                (PathBuf::from("b.ttf"), Blob::from_vec(bytes_b)),
                (PathBuf::from("a-dup.ttf"), Blob::from_vec(bytes_a)),
            ],
        );
        assert_eq!(loaded.len(), 3);
        assert_eq!(loaded.family_ids(), vec![fam_a, fam_b]);
        assert!(Arc::ptr_eq(&loaded.family_ids_arc(), &arc1));
        assert_eq!(loaded.family_ids_cached(&mut cache), &[fam_a, fam_b]);

        if shared_mode {
            let mut peer = loaded.clone();
            let _ = peer.load_preloaded(
                &mut collection,
                &mut aliases,
                [(PathBuf::from("c.ttf"), Blob::from_vec(bytes_c))],
            );
            assert_eq!(loaded.len(), 4);
            assert_eq!(loaded.family_ids(), vec![fam_a, fam_b, fam_c]);
            assert_eq!(loaded.family_ids_cached(&mut cache), &[fam_a, fam_b, fam_c]);
            assert!(loaded.shared_heap_bytes() > 0);
            assert_eq!(loaded.private_heap_bytes(), 0);
        } else {
            assert!(loaded.private_heap_bytes() > 0);
            assert_eq!(loaded.shared_heap_bytes(), 0);
        }
    }

    // Switching a caller snapshot cache to a distinct shared table of the same length refreshes.
    let mut collection = FontCollection::new();
    let mut aliases = FamilyAliases::default();
    let mut first = LoadedFiles::new_shared();
    let mut second = LoadedFiles::new_shared();
    let f1 = first.load_preloaded(
        &mut collection,
        &mut aliases,
        [(PathBuf::from("s1.ttf"), Blob::from_vec(make_test_font("SharedDistinct1", &['x'], false)))],
    )[0];
    let f2 = second.load_preloaded(
        &mut collection,
        &mut aliases,
        [(PathBuf::from("s2.ttf"), Blob::from_vec(make_test_font("SharedDistinct2", &['y'], false)))],
    )[0];
    assert_ne!(f1, f2);
    let mut cache = (0u64, 0usize, None);
    assert_eq!(first.family_ids_cached(&mut cache), &[f1]);
    assert_eq!(second.family_ids_cached(&mut cache), &[f2]);
}
