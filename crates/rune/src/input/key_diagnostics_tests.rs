use super::{DuplicateKey, FakeStrictEnv, resolve_strict};
use crate::{App, AppSpec, Cx, El, Env, GrowthSpec, OverlayTarget, Runtime, ScrollSpec, col, el};

fn panic_text(payload: Box<dyn std::any::Any + Send>) -> String {
    if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else if let Some(s) = payload.downcast_ref::<&'static str>() {
        (*s).to_owned()
    } else {
        String::new()
    }
}

fn duplicate_chips_view(duplicate: &bool, _: &mut Cx<bool>) -> El {
    let second_key = if *duplicate { "chip-rust" } else { "chip-go" };
    col().key("row").size(200.0, 120.0).children([
        el().key("chip-rust").size(40.0, 20.0),
        el().key(second_key).size(40.0, 20.0),
        el().key("chip-other").size(40.0, 20.0),
    ])
}

#[test]
fn duplicate_keys_report_across_independent_runtimes_without_warn_once_silencing() {
    // First runtime triggers warn_once for "chip-rust".
    let mut rt1 = Runtime::new(true, duplicate_chips_view, (200.0, 120.0), Env::default());
    rt1.frame(0.0);
    assert_eq!(rt1.duplicate_keys().len(), 1, "{:?}", rt1.duplicate_keys());
    let first = &rt1.duplicate_keys()[0];
    assert_eq!(first.key, "chip-rust");
    assert_eq!(first.parent_path, "row");
    assert_eq!(first.sibling_count, 3);
    assert!(first.message.contains("\"chip-rust\""), "{}", first.message);
    assert!(first.message.contains("\"row\""), "{}", first.message);

    // Second independent headless runtime using the exact same duplicate key still records it,
    // even though process/thread warn_once already printed for "chip-rust".
    let mut rt2 = Runtime::new(true, duplicate_chips_view, (200.0, 120.0), Env::default());
    rt2.frame(0.0);
    assert_eq!(rt2.duplicate_keys().len(), 1, "{:?}", rt2.duplicate_keys());
    assert_eq!(rt2.duplicate_keys()[0].key, "chip-rust");
    assert_eq!(rt2.duplicate_keys()[0].parent_path, "row");
    assert_eq!(rt2.duplicate_keys()[0].sibling_count, 3);

    // take_duplicate_keys drains the buffer.
    let taken: Vec<DuplicateKey> = rt2.take_duplicate_keys();
    assert_eq!(taken.len(), 1);
    assert!(rt2.duplicate_keys().is_empty());

    // Resolving the duplicate on a later commit clears duplicate_keys automatically.
    rt1.update(|dup, _| *dup = false);
    rt1.frame(1.0 / 60.0);
    assert!(rt1.duplicate_keys().is_empty(), "{:?}", rt1.duplicate_keys());
}

#[test]
fn public_enable_key_warnings_and_key_warnings_match_duplicate_keys() {
    let mut rt = Runtime::new(true, duplicate_chips_view, (200.0, 120.0), Env::default());
    assert!(rt.key_warnings().is_none());
    rt.enable_key_warnings();
    rt.frame(0.0);

    let warnings = rt.key_warnings().expect("warnings enabled");
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert_eq!(rt.duplicate_keys().len(), 1);
    assert_eq!(warnings[0], rt.duplicate_keys()[0].message);

    rt.update(|dup, _| *dup = false);
    rt.frame(1.0 / 60.0);
    assert!(rt.key_warnings().expect("warnings enabled").is_empty());
    assert!(rt.duplicate_keys().is_empty());
}

#[test]
fn default_mode_repairs_duplicate_siblings_to_dup_suffix_without_panicking() {
    let _env = FakeStrictEnv::new(None, None);
    let mut rt = Runtime::new(
        (),
        |_: &(), _| {
            col().key("cards").size(200.0, 120.0).children([
                el().key("card").size(20.0, 20.0),
                el().key("card").size(20.0, 20.0),
                el().key("card").size(20.0, 20.0),
            ])
        },
        (200.0, 120.0),
        Env::default(),
    );
    assert!(!rt.is_strict_keys());
    rt.frame(0.0);

    let keys: Vec<_> = rt
        .elements()
        .into_iter()
        .filter_map(|e| e.key)
        .filter(|k| k.starts_with("card") && k != "cards")
        .collect();
    assert_eq!(keys, ["card", "card#dup1", "card#dup2"]);
    assert_eq!(rt.duplicate_keys().len(), 2);
    assert!(rt.duplicate_keys().iter().all(|d| d.key == "card" && d.parent_path == "cards" && d.sibling_count == 3));
}

#[test]
fn strict_keys_panics_with_key_parent_path_and_sibling_count_and_passes_when_unique() {
    let _env = FakeStrictEnv::new(None, None);

    // Unique keys pass cleanly under Runtime::strict_keys(true).
    let mut clean_rt = Runtime::new(false, duplicate_chips_view, (200.0, 120.0), Env::default())
        .strict_keys(true);
    assert!(clean_rt.is_strict_keys());
    clean_rt.frame(0.0);
    assert!(clean_rt.duplicate_keys().is_empty());

    // Duplicate keys panic with key, parent path, and sibling count.
    let err = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let mut rt = Runtime::new(true, duplicate_chips_view, (200.0, 120.0), Env::default())
            .strict_keys(true);
        rt.frame(0.0);
    }))
    .expect_err("strict_keys(true) must panic on duplicate sibling keys");
    let msg = panic_text(err);
    assert!(msg.contains("chip-rust"), "expected duplicate key in panic: {msg}");
    assert!(msg.contains("\"row\""), "expected parent path in panic: {msg}");
    assert!(msg.contains("3 siblings"), "expected sibling count in panic: {msg}");

    // App::strict_keys(true) flows through headless_runtime too.
    let app_err = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let spec = AppSpec::new("strict-demo", (200.0, 120.0), || true, duplicate_chips_view);
        let mut rt = App::new(spec)
            .strict_keys(true)
            .headless_runtime((200.0, 120.0), Env::default());
        assert!(rt.is_strict_keys());
        rt.frame(0.0);
    }))
    .expect_err("App::strict_keys(true) must panic on duplicate sibling keys");
    let app_msg = panic_text(app_err);
    assert!(app_msg.contains("chip-rust"), "expected duplicate key in App panic: {app_msg}");
    assert!(app_msg.contains("\"row\""), "expected parent path in App panic: {app_msg}");
    assert!(app_msg.contains("3 siblings"), "expected sibling count in App panic: {app_msg}");

    // In-place set_strict_keys(true) toggles strict mode mid-session.
    let toggle_err = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let mut rt = Runtime::new(false, duplicate_chips_view, (200.0, 120.0), Env::default());
        rt.frame(0.0);
        rt.set_strict_keys(true);
        rt.update(|dup, _| *dup = true);
        rt.frame(1.0 / 60.0);
    }))
    .expect_err("set_strict_keys(true) must panic when duplicates appear on a later commit");
    assert!(panic_text(toggle_err).contains("chip-rust"));
}

#[test]
fn strict_keys_env_var_resolution_and_runtime_behavior() {
    // Pure precedence matrix for explicit override, RUNE_STRICT_KEYS, and RUNE_KEYS_STRICT.
    assert!(!resolve_strict(None, None, None));
    assert!(resolve_strict(None, Some("1"), None));
    assert!(resolve_strict(None, Some("true"), None));
    assert!(resolve_strict(None, Some("YES"), None));
    assert!(resolve_strict(None, Some("on"), None));
    assert!(!resolve_strict(None, Some("0"), None));
    assert!(!resolve_strict(None, Some("false"), None));
    assert!(!resolve_strict(None, Some("0"), Some("1")));
    assert!(resolve_strict(None, None, Some("1")));
    assert!(resolve_strict(Some(true), None, None));
    assert!(resolve_strict(Some(true), Some("0"), None));
    assert!(!resolve_strict(Some(false), Some("1"), None));
    assert!(!resolve_strict(Some(false), None, Some("1")));

    // End-to-end RUNE_STRICT_KEYS=1 makes default headless runtimes panic on duplicates.
    {
        let _env = FakeStrictEnv::new(Some("1"), None);
        let err = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let mut rt = Runtime::new(true, duplicate_chips_view, (200.0, 120.0), Env::default());
            assert!(rt.is_strict_keys());
            rt.frame(0.0);
        }))
        .expect_err("RUNE_STRICT_KEYS=1 must panic on duplicate sibling keys");
        let msg = panic_text(err);
        assert!(msg.contains("chip-rust"), "{msg}");
        assert!(msg.contains("\"row\""), "{msg}");
        assert!(msg.contains("3 siblings"), "{msg}");

        // Explicit strict_keys(false) opts out even when RUNE_STRICT_KEYS=1 is set.
        let mut opt_out = Runtime::new(true, duplicate_chips_view, (200.0, 120.0), Env::default())
            .strict_keys(false);
        assert!(!opt_out.is_strict_keys());
        opt_out.frame(0.0);
        assert_eq!(opt_out.duplicate_keys().len(), 1);
    }

    // Compatibility alias RUNE_KEYS_STRICT=1 works when RUNE_STRICT_KEYS is unset.
    {
        let _env = FakeStrictEnv::new(None, Some("1"));
        let err = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let mut rt = Runtime::new(true, duplicate_chips_view, (200.0, 120.0), Env::default());
            assert!(rt.is_strict_keys());
            rt.frame(0.0);
        }))
        .expect_err("RUNE_KEYS_STRICT=1 must panic on duplicate sibling keys");
        assert!(panic_text(err).contains("chip-rust"));
    }

    // RUNE_STRICT_KEYS=0 keeps default warn-and-repair behavior.
    {
        let _env = FakeStrictEnv::new(Some("0"), Some("1"));
        let mut rt = Runtime::new(true, duplicate_chips_view, (200.0, 120.0), Env::default());
        assert!(!rt.is_strict_keys());
        rt.frame(0.0);
        assert_eq!(rt.duplicate_keys().len(), 1);
    }
}

#[test]
fn duplicate_keys_capture_virtual_rows_and_portals() {
    let _env = FakeStrictEnv::new(None, None);

    // Virtual row duplicates are recorded with parent path and total row count.
    fn virtual_view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("scroll")
            .size(200.0, 200.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(
                col()
                    .key("rows")
                    .w_full()
                    .growth(GrowthSpec::default())
                    .virtual_rows(
                        3,
                        40.0,
                        |_: &(), i| if i < 2 { "same".into() } else { "unique".into() },
                        |_: &(), _| el().h(20.0),
                    ),
            )
    }
    let mut vrt = Runtime::new((), virtual_view, (200.0, 200.0), Env::default());
    vrt.frame(0.0);
    assert_eq!(vrt.duplicate_keys().len(), 1, "{:?}", vrt.duplicate_keys());
    assert_eq!(vrt.duplicate_keys()[0].key, "same");
    assert_eq!(vrt.duplicate_keys()[0].parent_path, "scroll/rows");
    assert_eq!(vrt.duplicate_keys()[0].sibling_count, 3);

    // Portal subtree duplicates are recorded too.
    fn portal_view(_: &(), _: &mut Cx<()>) -> El {
        col().key("root").size(200.0, 200.0).children([
            el().key("host").overlay_target(OverlayTarget::new("layer")),
            el().key("owner").portal(
                OverlayTarget::new("layer"),
                col().key("menu").children([el().key("act"), el().key("act")]),
            ),
        ])
    }
    let mut prt = Runtime::new((), portal_view, (200.0, 200.0), Env::default());
    prt.frame(0.0);
    assert_eq!(prt.duplicate_keys().len(), 1, "{:?}", prt.duplicate_keys());
    assert_eq!(prt.duplicate_keys()[0].key, "act");
    assert_eq!(prt.duplicate_keys()[0].parent_path, "menu");
    assert_eq!(prt.duplicate_keys()[0].sibling_count, 2);
}

#[test]
fn single_pass_unique_detects_duplicates_across_widths_and_matches_exact_repair() {
    use super::{SeenHashes, clean, repair, unique};

    // Leaf and single-child leaf trees short-circuit `clean` before touching TLS `SEEN_HASHES`.
    assert!(clean(&el().key("leaf")));
    assert!(clean(&col().key("wrap").child(el().key("only"))));

    // Sweep sibling counts from 1 up to 10,000 (covering <= 8 inline path, table growth across
    // multiple doublings, and generation-stamp reuse without clearing).
    let mut scratch = Vec::new();
    for count in [1usize, 2, 7, 8, 9, 16, 17, 64, 513, 2_048, 10_000] {
        let unique_kids: Vec<El> = (0..count).map(|i| el().key(format!("item:{i}"))).collect();
        assert!(
            unique(&[], &unique_kids, &mut scratch),
            "all {count} distinct keys must pass unique()"
        );
        let mut clean_tree = col().key("list").children(unique_kids);
        assert!(clean(&clean_tree));
        assert!(repair(&mut clean_tree).is_empty());

        if count >= 2 {
            // Place a duplicate at the tail colliding with an early key (and interleaved unkeyed
            // siblings so index order differs from keyed count).
            let dup_target = count / 3;
            let mut dup_kids: Vec<El> = (0..count)
                .map(|i| {
                    if i == count - 1 {
                        el().key(format!("item:{dup_target}"))
                    } else if i % 11 == 0 && i != dup_target {
                        el()
                    } else {
                        el().key(format!("item:{i}"))
                    }
                })
                .collect();
            assert!(
                !unique(&[], &dup_kids, &mut scratch),
                "duplicate among {count} siblings must fail unique()"
            );
            // Also verify split `shared` + `own` slices across the boundary.
            let split = count / 2;
            assert!(
                !unique(&dup_kids[..split], &dup_kids[split..], &mut scratch),
                "duplicate spanning shared/own slices at count={count} must fail unique()"
            );
            let mut dup_tree = col().key("list").children(std::mem::take(&mut dup_kids));
            assert!(!clean(&dup_tree));
            let found = repair(&mut dup_tree);
            assert_eq!(found.len(), 1);
            assert_eq!(found[0].key, format!("item:{dup_target}"));
            assert_eq!(found[0].parent_path, "list");
            assert_eq!(found[0].sibling_count, count);
            assert_eq!(
                dup_tree.children[count - 1].key.to_string_opt().as_deref(),
                Some(format!("item:{dup_target}#dup1").as_str())
            );
            assert!(clean(&dup_tree));
        }
    }

    // Direct `SeenHashes` table edge cases: hash-slot collisions (linear probing across wrapped
    // table end) and `u16::MAX` stamp wraparound (`65_535 -> 0 -> 1`).
    let mut table = SeenHashes {
        slots: vec![0u64; 32],
        stamp: u16::MAX - 1,
    };
    let s1 = table.begin();
    assert_eq!(s1, u16::MAX);
    let mut c1 = 0usize;
    // All 16 hashes map to slot 31 (`slot_index == 31`) forcing wrap-around probing into 0..14.
    for i in 0..16u64 {
        let h = (i << 32) | (i ^ 31);
        assert!(table.insert(s1, h, &mut c1));
    }
    // Exact duplicate hash and same lower-48-bit hash with different upper 16 bits report a hit.
    assert!(!table.insert(s1, (7u64 << 32) | (7u64 ^ 31), &mut c1));
    assert!(!table.insert(s1, (0xbeef_u64 << 48) | (7u64 << 32) | (7u64 ^ 31), &mut c1));
    // Next `begin()` wraps `u16::MAX -> 0 -> 1` and clears stale stamps cleanly.
    let s2 = table.begin();
    assert_eq!(s2, 1);
    let mut c2 = 0usize;
    assert!(table.insert(s2, (7u64 << 32) | (7u64 ^ 31), &mut c2));
}

#[test]
fn seen_hashes_high_bits_stay_consistent_across_grow_and_stamp_wrap() {
    use super::SeenHashes;

    let mut table = SeenHashes::default();
    let s = table.begin();
    assert_eq!(s, 1);
    let mut count = 0usize;
    let base_fp = 0x0012_3456_789a_u64 & SeenHashes::HASH_MASK;
    let h_hi = (0xa55a_u64 << 48) | base_fp;
    assert!(table.insert(s, h_hi, &mut count));
    for i in 1..25u64 {
        assert!(table.insert(s, (i << 48) | (base_fp.wrapping_add(i * 131) & SeenHashes::HASH_MASK), &mut count));
    }
    assert!(table.slots.len() >= 64 && table.slots.len().is_power_of_two());
    assert!(!table.insert(s, h_hi, &mut count));
    assert!(!table.insert(s, base_fp, &mut count));
    // Flipping bit 47 changes the 48-bit fingerprint, so it must insert distinctly.
    assert!(table.insert(s, base_fp ^ (1u64 << 47), &mut count));

    // Full wraparound from `u16::MAX` (65_535) skips `0` and resets all slots.
    table.stamp = 65_535;
    assert_eq!(table.begin(), 1);
    assert!(table.slots.iter().all(|&slot| slot == 0));
    let mut fresh_count = 0usize;
    assert!(table.insert(1, h_hi, &mut fresh_count));
}

#[test]
fn el_key_hash_inline_shared_parity_overwrites_and_utf8_boundaries() {
    use std::rc::Rc;

    use super::{clean, repair, unique};
    use crate::el::virtual_list::RowKey;
    use crate::el::{ElColdSlot, ElKey};

    assert!(ElColdSlot::NONE.is_none());
    assert!(!el().scroll(ScrollSpec { stick_bottom: false }).cold.is_none());
    assert!(!ElKey::NONE.is_some());
    assert_eq!(ElKey::NONE.key_hash(), None);

    let max_inline = "Z".repeat(ElKey::INLINE_CAP);
    let long_shared = "S".repeat(64);
    for len in 0..=64usize {
        let raw: String = (0..len).map(|i| (b'a' + (i % 26) as u8) as char).collect();
        let from_str = el().key(raw.as_str());
        let from_rc = el().key(Rc::<str>::from(raw.as_str()));
        assert!(from_str.key.is_some() && from_rc.key.is_some());
        assert_eq!(from_str.key.as_bytes(), Some(raw.as_bytes()));
        assert_eq!(from_rc.key.as_bytes(), Some(raw.as_bytes()));
        assert_eq!(from_str.key.key_hash(), from_rc.key.key_hash(), "parity mismatch at len={len}");

        let mut overwritten = ElKey::NONE;
        overwritten.set_from_memo_key(max_inline.as_str());
        overwritten.set_from_memo_key(raw.as_str());
        assert_eq!(overwritten.key_hash(), from_rc.key.key_hash(), "memo overwrite len={len}");

        overwritten.set_text(max_inline.clone());
        overwritten.set_text(raw.clone());
        assert_eq!(overwritten.key_hash(), from_rc.key.key_hash(), "text overwrite len={len}");

        let rk_max = RowKey::new(&max_inline);
        let rk_raw = RowKey::new(&raw);
        overwritten.set_from_row_key(&rk_max);
        overwritten.set_from_row_key(&rk_raw);
        assert_eq!(overwritten.key_hash(), from_rc.key.key_hash(), "row_key overwrite len={len}");

        overwritten.set_from_memo_key(Rc::<str>::from(long_shared.as_str()));
        overwritten.set_from_memo_key(raw.as_str());
        assert_eq!(overwritten.key_hash(), from_rc.key.key_hash(), "shared->short len={len}");

        overwritten.replace_rc(None);
        assert!(!overwritten.is_some());
        assert_eq!(overwritten.key_hash(), None);
    }

    let mut scratch = Vec::new();
    let ascii_cases: Vec<String> = [0, 1, 7, 8, 9, 15, 16, 17, 22, 23]
        .into_iter()
        .map(|n| (0..n).map(|i| (b'0' + (i % 10) as u8) as char).collect())
        .collect();
    let utf8_cases = [
        "é",
        "é🦀",
        "éééééééé",
        "🦀🦀🦀🦀",
        "ééééééééééé",
        "café-key-longer-than-twenty-two-bytes-🦀",
    ];
    for raw in ascii_cases.iter().map(String::as_str).chain(utf8_cases) {
        let rc: Rc<str> = Rc::from(raw);
        assert_eq!(el().key(raw).key.key_hash(), el().key(Rc::clone(&rc)).key.key_hash(), "raw={raw:?}");
        for width in [2usize, 8, 16] {
            let mut kids: Vec<El> = (0..width - 2).map(|i| el().key(format!("u-{i}"))).collect();
            kids.push(el().key(raw));
            kids.push(el().key(Rc::clone(&rc)));
            assert!(!unique(&[], &kids, &mut scratch), "width={width} raw={raw:?}");
            let mut tree = col().key("p").children(kids);
            assert!(!clean(&tree), "width={width} raw={raw:?}");
            let found = repair(&mut tree);
            assert_eq!(found.len(), 1, "width={width} raw={raw:?}");
            assert_eq!(found[0].key, raw);
            assert!(clean(&tree), "width={width} raw={raw:?}");
        }
    }
}

#[test]
fn unique_and_clean_cover_widths_shared_memos_and_first_deep() {
    use std::rc::Rc;

    use super::{clean, memo_children_have_duplicates, repair, unique};
    use crate::memo::{Built, BuiltRc, Shared};

    fn make_memo(key: &str, children: Vec<El>) -> El {
        let mut root = el().key(key);
        let duplicate_keys = memo_children_have_duplicates(&root, &children);
        let shared = Rc::new(Shared {
            children: children.into_boxed_slice(),
            focused_input: false,
            duplicate_keys,
            has_virtual: false,
            has_portal: false,
            has_overlay_target: false,
            reusable: false,
            has_path_bind: false,
            has_pixels: false,
            has_surface: false,
            has_retained: false,
            has_extra_tail: false,
            has_input_or_ime: false,
        });
        root.cold.set_memo(BuiltRc::new(Built {
            id: 0,
            identity: None,
            reusable: false,
            has_path_bind: false,
            has_pixels: false,
            has_surface: false,
            has_portal: false,
            has_overlay_target: false,
            has_retained: false,
            retained_siblings: None,
            region: false,
            own_bytes: 0,
            closure_extra_bytes: 0,
            max_subtree_bytes: 0,
            root: el(),
            children: shared,
        }));
        root
    }

    let mut scratch = Vec::new();
    for len in [0usize, 1, 2, 3, 4, 5, 6, 7, 8, 9, 100] {
        let uniq: Vec<El> = (0..len).map(|i| el().key(format!("n{i}"))).collect();
        assert!(unique(&[], &uniq, &mut scratch));
        assert!(unique(&uniq, &[], &mut scratch));
        assert!(clean(&col().children(uniq)));

        // Sparse: leading unkeyed sibling forces the `small[..8]` path even when `len > 8`.
        let sparse: Vec<El> = (0..len).map(|i| if i == 0 { el() } else { el().key(format!("s{i}")) }).collect();
        assert!(unique(&[], &sparse, &mut scratch));
        assert!(clean(&col().children(sparse)));
    }

    // `own[0..2]` keyed with unkeyed tail (lazy `grow` path).
    let mut sparse_head: Vec<El> = (0..100).map(|i| if i < 2 { el().key(format!("h{i}")) } else { el() }).collect();
    assert!(unique(&[], &sparse_head, &mut scratch));
    sparse_head[99] = el().key("h0");
    assert!(!unique(&[], &sparse_head, &mut scratch));

    // Sealed memo placeholder: `is_none()` is false even when `root.cold` is empty.
    let clean_memo = make_memo("m", (0..4).map(|i| el().key(format!("sh-{i}"))).collect());
    assert!(!clean_memo.cold.is_none());
    assert!(clean(&clean_memo));

    // Extended memo (non-empty `shared` + extra `own`), covering small and spilled paths.
    for extra in [1usize, 2, 8, 12] {
        let mut ok_memo = make_memo("m", (0..4).map(|i| el().key(format!("sh-{i}"))).collect());
        for i in 0..extra {
            ok_memo.push_child(el().key(format!("own-{i}")));
        }
        assert!(clean(&ok_memo), "extra={extra}");
        let mut dup_memo = ok_memo;
        dup_memo.push_child(el().key("sh-2"));
        assert!(!clean(&dup_memo), "extra={extra}");
        let found = repair(&mut dup_memo);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].key, "sh-2");
        assert!(clean(&dup_memo));
    }

    // Spill while scanning `shared` (`shared.len() == 10`, `own.len() == 2`).
    let shared_wide: Vec<El> = (0..10).map(|i| el().key(format!("sw-{i}"))).collect();
    let own_ok = [el().key("o-0"), el().key("o-1")];
    let own_dup = [el().key("o-0"), el().key("sw-1")];
    assert!(unique(&shared_wide, &own_ok, &mut scratch));
    assert!(!unique(&shared_wide, &own_dup, &mut scratch));

    // 2-child duplicate nested under a wide keyed parent (`Shallow::Dup` inside `check_slice_fused`).
    let mut wide_shallow_dup = col().key("w").children((0..12).map(|i| {
        if i == 7 {
            col().key("r7").children([el().key("dup"), el().key("dup")])
        } else {
            col().key(format!("r{i}")).children([el().key("a"), el().key("b")])
        }
    }));
    assert!(!clean(&wide_shallow_dup));
    let found = repair(&mut wide_shallow_dup);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].parent_path, "w/r7");
    assert_eq!(found[0].key, "dup");
    assert!(clean(&wide_shallow_dup));

    // `first_deep` recursion parity inside `check_slice_fused`.
    let make_wide_20 = || {
        (0..20)
            .map(|i| match i % 3 {
                0 => el().key(format!("k{i}")),
                1 => col().key(format!("k{i}")).child(el().key("leaf")),
                _ => col().key(format!("k{i}")).children([el().key("x"), el().key("y")]),
            })
            .collect::<Vec<_>>()
    };
    assert!(clean(&col().key("root").children(make_wide_20())));

    let mut deep_late = make_wide_20();
    deep_late[15] = col().key("k15").children([el().key("a"), el().key("b"), el().key("a")]);
    let mut tree_late = col().key("root").children(deep_late);
    assert!(!clean(&tree_late));
    let found = repair(&mut tree_late);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].parent_path, "root/k15");
    assert!(clean(&tree_late));

    // Clean deep child at index 0 does not mask a dirty deep child at index 15.
    let mut deep_both = make_wide_20();
    deep_both[0] = col().key("k0").children([el().key("p"), el().key("q"), el().key("r")]);
    deep_both[15] = col().key("k15").child(make_memo("dm", vec![el().key("d"), el().key("d")]));
    let mut tree_both = col().key("root").children(deep_both);
    assert!(!clean(&tree_both));
    let found = repair(&mut tree_both);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].parent_path, "root/k15/dm");
    assert!(clean(&tree_both));
}
