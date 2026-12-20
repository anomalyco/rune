use super::*;

#[test]
fn masking_reads_the_secure_setting_the_reveal_toggle_and_the_line_mode() {
    let hidden = Masking::Hidden { multiline: false };
    assert_eq!(TextEdit::new("pw").masking(), Masking::Plain);
    assert_eq!(TextEdit::new("pw").secure().masking(), hidden, "a field not yet mounted is single-line");
    assert_eq!(TextEdit::new("pw").secure().revealed(true).masking(), Masking::Shown);

    // The toggle is kept on a plain field, so builders may set it before `secure`.
    let mut e = TextEdit::new("pw").revealed(true);
    assert_eq!((e.masking(), e.display().0.as_str()), (Masking::Plain, "pw"));
    e.set_secure(true);
    assert_eq!(e.masking(), Masking::Shown);
    e.set_secure(false);
    e.set_secure(true);
    assert_eq!(e.masking(), Masking::Shown, "turning secure off and on keeps the toggle");

    e.set_revealed(false);
    e.set_single_line(false);
    assert_eq!(e.masking(), Masking::Hidden { multiline: true });
    assert!(e.is_masked() && e.is_hidden_multiline());
    e.set_single_line(true);
    assert!(e.is_masked() && !e.is_hidden_multiline());
}

#[test]
fn conceal_keeps_exactly_the_mask_the_hidden_field_drew() {
    for (single, text) in [(true, "hé🙂"), (false, "two\nlines"), (true, ""), (false, "")] {
        let mut e = TextEdit::new(text).secure();
        e.set_single_line(single);
        let drawn = e.display().0;
        e.set_revealed(true);
        e.conceal();
        assert_eq!(e.masking(), Masking::Hidden { multiline: !single });
        assert_eq!((e.text.as_str(), e.display().0), (drawn.as_str(), drawn.clone()));
    }
    let mut plain = TextEdit::new("kept").revealed(true);
    plain.conceal();
    assert_eq!((plain.text.as_str(), plain.is_revealed()), ("kept", true), "a plain field has nothing to conceal");
}

#[test]
fn debug_redacts_secure_text_and_selection_offsets() {
    let edit = TextEdit::new("thirteen-char").secure();
    let dbg = format!("{edit:?}");
    assert!(!dbg.contains("thirteen-char"), "Debug leaked secret: {dbg}");
    assert!(!dbg.contains("13"), "Debug leaked secret length via anchor/focus: {dbg}");
    assert!(dbg.contains("[redacted]"), "{dbg}");
}

#[test]
fn a_mid_character_byte_maps_to_the_bullet_before_it() {
    // A pointer hit or a highlight can land inside a character; the display index floors to the
    // character's start instead of slicing the mask there.
    let bullet = '•'.len_utf8();
    let one = TextEdit::new("é").secure();
    assert_eq!(one.display_index(1), 0, "byte 1 is inside 'é'");
    let e = TextEdit::new("héllo").secure();
    assert_eq!(e.display_index(2), bullet, "byte 2 is inside 'é'");
    assert_eq!(e.display_index(3), 2 * bullet);
    assert_eq!(e.display_index(0), 0);
    assert_eq!(e.display_index(usize::MAX), 5 * bullet, "past the end is the end");
    assert_eq!(e.model_index(2 * bullet), 3, "the reverse map still lands on 'é''s end");
}

#[test]
fn refresh_view_snapshot_into_reuses_plain_capacity_and_never_reuses_secure() {
    let mut edit = TextEdit::new("hello world, enough bytes to heap allocate cleanly!");
    let mut dst = edit.view_snapshot();
    dst.text.reserve(256);
    let ptr = dst.text.as_ptr();
    let cap = dst.text.capacity();

    edit.insert(" more text");
    edit.refresh_view_snapshot_into(&mut dst);
    assert_eq!(dst.text.as_ptr(), ptr, "plain snapshot refresh must reuse dst.text allocation");
    assert_eq!(dst.text.capacity(), cap);
    assert_eq!(dst.text, edit.text);
    assert!(dst.same_model(&edit));
    assert_eq!(dst.content_revision(), edit.content_revision());
    assert!(dst.certified_text_hash().is_none(), "snapshot refresh must leave certified=false until certified");

    // `reset_for_non_secure_pool` retains text bytes and capacity for plain snapshots so matching
    // refreshes skip clearing and copying while resetting non-text metadata and cached hashes.
    assert!(dst.reset_for_non_secure_pool());
    assert_eq!(dst.text, edit.text);
    assert_eq!(dst.text.as_ptr(), ptr);
    assert_eq!(dst.text.capacity(), cap);

    // Secure source or destination must never reuse capacity and must drop/replace cleanly.
    let mut sec = TextEdit::new("top-secret-password").secure();
    assert!(!sec.reset_for_non_secure_pool(), "secure TextEdit must refuse non-secure pool reset");
    assert_eq!(sec.text, "top-secret-password");
    sec.refresh_view_snapshot_into(&mut dst);
    assert!(dst.is_secure());
    assert_ne!(dst.text.as_ptr(), ptr);
    assert_eq!(dst.text, "top-secret-password");

    let sec_ptr = dst.text.as_ptr();
    edit.refresh_view_snapshot_into(&mut dst);
    assert!(!dst.is_secure());
    assert_ne!(dst.text.as_ptr(), sec_ptr, "plain refresh over secure dst must replace & wipe old dst");
    assert_eq!(dst.text, edit.text);
}

#[test]
fn prefix_shared_splice_hash_matches_full_hash_and_detects_direct_text_mutation() {
    let mut edit = TextEdit::new("0123456789abcdef\nsecond line with 日本語 and 🙂\nthird line");
    let full_check = |e: &TextEdit, label: &str| {
        let (_, live_hash) = e.text_fingerprint();
        assert_eq!(TextEdit::hash_bytes(e.text.as_bytes()), live_hash, "{label}");
        assert_eq!(e.cached_text_hash(), Some(live_hash), "{label}: cached hash must match live bytes");
        let le = e.last_edit().expect("last_edit present");
        assert_eq!(le.new_hash, live_hash, "{label}: LastEdit.new_hash must match full hash");
    };

    // Edits at start, unaligned middle offsets (1..17), and end.
    for (i, pos) in [0usize, 1, 7, 8, 9, 15, 16, 17, 25].into_iter().enumerate() {
        let prev = edit.text_fingerprint().1;
        let at = edit.text.floor_char_boundary(pos.min(edit.text.len()));
        edit.set_caret(at);
        edit.insert(if i % 2 == 0 { "X" } else { "漢" });
        assert_eq!(edit.last_edit().unwrap().prev_hash, prev, "step {i}: prev_hash must match");
        full_check(&edit, "insert");
    }

    // Undo and redo preserve exact pre/post hashes.
    let before_undo = edit.text_fingerprint().1;
    edit.undo();
    assert_eq!(edit.last_edit().unwrap().prev_hash, before_undo);
    full_check(&edit, "undo");
    let before_redo = edit.text_fingerprint().1;
    edit.redo();
    assert_eq!(edit.last_edit().unwrap().prev_hash, before_redo);
    full_check(&edit, "redo");

    // Out-of-band direct writes to `pub text: String` (both length-changing and same-length UTF-8)
    // must never reuse a stale cached hash as `prev_hash`.
    let mut direct = TextEdit::new("a\nb\nc");
    direct.set_caret(5);
    direct.insert("!");
    direct.set_selection(5, 6);
    direct.insert("");
    assert_eq!(direct.text, "a\nb\nc");
    let stale_hash = direct.cached_text_hash().expect("cached hash after splice");
    assert_eq!(stale_hash, TextEdit::hash_bytes(b"a\nb\nc"));

    // Same-byte-length direct overwrite (`5` bytes -> `5` bytes).
    direct.text = String::from("a\n€");
    assert_eq!(direct.text.len(), 5);
    let live_direct_hash = direct.text_fingerprint().1;
    assert_ne!(live_direct_hash, stale_hash);
    direct.set_caret(5);
    direct.insert("!");
    let le = direct.last_edit().expect("last_edit after direct overwrite");
    assert_eq!(le.prev_hash, live_direct_hash, "splice must hash live bytes, never stale cached hash");
    assert_eq!(le.new_hash, TextEdit::hash_bytes("a\n€!".as_bytes()));

    // Length-changing direct push invalidates cached_text_hash immediately.
    direct.text.push_str(" extra");
    assert!(direct.cached_text_hash().is_none(), "length mismatch must invalidate cached_text_hash");
}

#[test]
fn non_secure_snapshot_capacity_and_view_snapshot_bound_large_slack() {
    // Below 64 KiB: exact-fit capacity.
    for len in [0usize, 1, 64, 4096, 64 * 1024 - 1] {
        assert_eq!(non_secure_snapshot_capacity(len), len, "len={len} must be exact-fit");
    }

    // At or above 64 KiB: len + clamp(len >> 4, 16 KiB, 256 KiB), rounded to 4 KiB.
    assert_eq!(non_secure_snapshot_capacity(64 * 1024), 80 * 1024);
    assert_eq!(non_secure_snapshot_capacity(200 * 1024), 216 * 1024);
    assert_eq!(non_secure_snapshot_capacity(1024 * 1024), 1024 * 1024 + 64 * 1024);
    assert_eq!(
        non_secure_snapshot_capacity(10 * 1024 * 1024),
        10 * 1024 * 1024 + 256 * 1024,
        "10 MiB snapshot must add +256 KiB (+2.5%), never 2x double to 20 MiB",
    );
    assert_eq!(
        non_secure_snapshot_capacity(10 * 1024 * 1024 + 1),
        10 * 1024 * 1024 + 256 * 1024 + 4096,
    );

    // Unedited mounts stay exact-fit across all sizes; edited non-secure snapshots reserve bounded
    // slack only at >= 64 KiB, while secure snapshots stay exact-fit.
    for len in [16 * 1024, 200 * 1024, 1024 * 1024, 10 * 1024 * 1024] {
        let mut edit = TextEdit::new("a".repeat(len));
        assert!(edit.last_edit().is_none());
        let unedited = edit.view_snapshot();
        assert_eq!(
            unedited.text.capacity(),
            unedited.text.len(),
            "unedited mount at len={len} must keep zero slack",
        );

        edit.insert("b");
        assert!(edit.last_edit().is_some());
        let edited = edit.view_snapshot();
        let expected_cap = non_secure_snapshot_capacity(edited.text.len());
        assert_eq!(edited.text.capacity(), expected_cap, "edited len={len}");
        assert!(
            edited.text.capacity() <= edited.text.len() + 256 * 1024 + 4096,
            "edited cap must never double at len={len}: cap={}",
            edited.text.capacity(),
        );

        let mut sec = TextEdit::new("s".repeat(len)).secure();
        sec.insert("!");
        let sec_snap = sec.view_snapshot();
        assert_eq!(
            sec_snap.text.capacity(),
            sec_snap.text.len(),
            "secure snapshot at len={len} must stay exact-fit",
        );
    }
}

#[test]
fn refresh_view_snapshot_into_grows_and_shrinks_with_bounded_slack() {
    // 10 MiB exact-fit snapshot growing by 1 byte allocates bounded +256 KiB slack instead of 20 MiB.
    let mut big = TextEdit::new("x".repeat(10 * 1024 * 1024));
    let mut dst = big.view_snapshot();
    assert_eq!(dst.text.capacity(), 10 * 1024 * 1024);
    let old_ptr = dst.text.as_ptr();

    big.insert("!");
    big.refresh_view_snapshot_into(&mut dst);
    assert_ne!(dst.text.as_ptr(), old_ptr, "grow must reallocate fresh buffer");
    assert_eq!(dst.text.capacity(), non_secure_snapshot_capacity(big.text.len()));
    assert!(dst.text.capacity() <= big.text.len() + 256 * 1024 + 4096);

    // Steady-state edit inside headroom reuses buffer in place.
    let grown_ptr = dst.text.as_ptr();
    let grown_cap = dst.text.capacity();
    big.insert("more");
    big.refresh_view_snapshot_into(&mut dst);
    assert_eq!(dst.text.as_ptr(), grown_ptr);
    assert_eq!(dst.text.capacity(), grown_cap);

    // Shrink to >= 64 KiB uses bounded large capacity.
    big.replace_text(&"y".repeat(100 * 1024));
    big.refresh_view_snapshot_into(&mut dst);
    assert_eq!(dst.text.capacity(), non_secure_snapshot_capacity(100 * 1024));

    // Shrink to small non-empty uses `(len * 2).max(4096)`.
    big.replace_text("short");
    big.refresh_view_snapshot_into(&mut dst);
    assert_eq!(dst.text.capacity(), 4096);

    // Shrink to empty from > 64 KiB drops heap allocation completely (`cap == 0`).
    big.replace_text(&"z".repeat(200 * 1024));
    big.refresh_view_snapshot_into(&mut dst);
    assert!(dst.text.capacity() >= 200 * 1024);
    big.replace_text("");
    big.refresh_view_snapshot_into(&mut dst);
    assert_eq!(dst.text.capacity(), 0);
    assert!(dst.text.is_empty());

    // Small grow uses `(len * 2).max(64)`.
    let mut small = TextEdit::new("hi");
    let mut small_dst = small.view_snapshot();
    small.insert(" there");
    small.refresh_view_snapshot_into(&mut small_dst);
    assert_eq!(small_dst.text.capacity(), 64);
}

#[test]
#[allow(unsafe_code)]
fn wipe_zeroes_full_capacity_including_spare_tail() {
    let mut s = String::with_capacity(8192);
    s.push_str(&"S".repeat(8192));
    s.truncate(128);
    let cap = s.capacity();
    let ptr = s.as_ptr();
    wipe(&mut s);
    assert!(s.is_empty());
    assert_eq!(s.capacity(), cap);
    assert_eq!(s.as_ptr(), ptr);
    // SAFETY: `wipe` wrote zeros across all `cap` bytes of `s`'s live allocation and kept it live.
    let raw = unsafe { std::slice::from_raw_parts(ptr, cap) };
    assert!(raw.iter().all(|&b| b == 0), "wipe must zero 100% of allocated capacity");
}

#[test]
fn certified_snapshot_hashes_match_xxh64_and_invalidate_on_mutation_or_reallocation() {
    // Known RFC 8878 seed-0 XXH64 test vectors.
    assert_eq!(TextEdit::hash_bytes(b""), 0xEF46_DB37_51D8_E999);
    assert_eq!(TextEdit::hash_bytes(b"abc"), 0x44BC_2CF5_AD77_0999);
    assert_eq!(TextEdit::hash_bytes(b"hello"), 0x26C7_827D_889F_6DA3);

    // Streaming split across every 0..=96 byte length matches one-shot hash.
    let sample: Vec<u8> = (0u8..96)
        .map(|i| i.wrapping_mul(41).wrapping_add(13))
        .collect();
    for len in 0..=sample.len() {
        let slice = &sample[..len];
        let want = TextEdit::hash_bytes(slice);
        for split in 0..=len {
            let mut h = TextHasher::new();
            h.update(&slice[..split]);
            h.update(&slice[split..]);
            assert_eq!(h.finish(), want, "len={len} split={split}");
        }
    }

    // Small (<= 32 KiB) unedited snapshot certifies on the one-shot path with exact-fit capacity.
    let small = TextEdit::new("small plain text");
    let small_snap = small.view_snapshot_certified();
    assert_eq!(small_snap.text.capacity(), small_snap.text.len());
    assert_eq!(
        small_snap.certified_text_hash(),
        Some(TextEdit::hash_bytes(b"small plain text"))
    );

    // Large chunked (> 32 KiB) snapshot with multibyte UTF-8 straddling the 16 KiB boundary.
    let mut initial = String::from("A");
    initial.push_str(&"日本語🙂abcde\n".repeat(4000));
    assert!(initial.len() > 64 * 1024);
    let mut model = TextEdit::new(initial);
    let snap = model.view_snapshot_certified();
    assert_eq!(
        snap.text.capacity(),
        snap.text.len(),
        "unedited snapshot stays exact-fit"
    );
    let h0 = TextEdit::hash_bytes(model.text.as_bytes());
    assert_eq!(snap.certified_text_hash(), Some(h0));
    assert!(model.view_snapshot().certified_text_hash().is_none());

    // Cloning, reassigning same-length buffer, reserving capacity, pushing, editing, clearing, or
    // resetting for pool reuse must all invalidate the certified tag.
    let cloned = snap.clone();
    assert!(
        cloned.certified_text_hash().is_none(),
        "clone gets a new ptr and drops certified tag"
    );

    let mut reassigned = model.view_snapshot_certified();
    let replacement = "x".repeat(reassigned.text.len());
    reassigned.text = replacement;
    assert!(
        reassigned.certified_text_hash().is_none(),
        "same-length reassignment changes ptr"
    );

    let mut grown = model.view_snapshot_certified();
    grown.text.reserve(4096);
    assert!(
        grown.certified_text_hash().is_none(),
        "capacity change invalidates certified tag"
    );

    let mut pushed = model.view_snapshot_certified();
    pushed.text.push('!');
    assert!(
        pushed.certified_text_hash().is_none(),
        "length change invalidates certified tag"
    );

    let mut cleared = model.view_snapshot_certified();
    cleared.clear_certified_text_hash();
    assert!(cleared.certified_text_hash().is_none());

    let mut edited = model.view_snapshot_certified();
    edited.insert("!");
    assert!(edited.certified_text_hash().is_none());

    // Controlled splice preserves bounded large slack on view_snapshot_certified and matches
    // last_edit.new_hash on both fresh and pooled refreshes.
    model.set_selection(0, 1);
    model.insert("Z");
    let h1 = model.last_edit().expect("last_edit after insert").new_hash;
    assert_eq!(h1, TextEdit::hash_bytes(model.text.as_bytes()));
    let edited_snap = model.view_snapshot_certified();
    assert_eq!(
        edited_snap.text.capacity(),
        non_secure_snapshot_capacity(model.text.len())
    );
    assert_eq!(edited_snap.certified_text_hash(), Some(h1));

    let mut pooled = model.view_snapshot();
    assert!(pooled.reset_for_non_secure_pool());
    assert!(pooled.certified_text_hash().is_none());
    model.refresh_view_snapshot_certified_into(&mut pooled);
    assert_eq!(pooled.certified_text_hash(), Some(h1));

    // In-place same-length direct write leaves revision/ptr/len intact; certified refresh must
    // still hash live bytes and never return the stale last_edit hash.
    let rev = model.content_revision();
    let ptr = model.text.as_ptr();
    let len = model.text.len();
    model.text.replace_range(0..1, "Q");
    assert_eq!(
        (
            model.content_revision(),
            model.text.as_ptr(),
            model.text.len()
        ),
        (rev, ptr, len)
    );
    model.refresh_view_snapshot_certified_into(&mut pooled);
    let h2 = pooled
        .certified_text_hash()
        .expect("certified after direct overwrite");
    assert_eq!(h2, TextEdit::hash_bytes(model.text.as_bytes()));
    assert_ne!(h2, h1);

    // Empty, secure, and secure-destination snapshots stay uncertified.
    assert!(
        TextEdit::new("")
            .view_snapshot_certified()
            .certified_text_hash()
            .is_none()
    );
    let sec = TextEdit::new("secret").secure();
    assert!(
        sec.view_snapshot_certified()
            .certified_text_hash()
            .is_none()
    );
    let mut sec_dst = TextEdit::new("old-secret").secure();
    model.refresh_view_snapshot_certified_into(&mut sec_dst);
    assert!(sec_dst.certified_text_hash().is_none());
    assert!(!sec_dst.is_secure());

    // Active IME preedit and display transforms stay uncertified (not direct-display).
    let mut composing = TextEdit::new("hello");
    let _ = composing.ime(&Ime::Preedit("n".into(), Some((0, 1)), Vec::new()));
    assert!(
        composing
            .view_snapshot_certified()
            .certified_text_hash()
            .is_none()
    );
    let mut concealed = TextEdit::new("hello");
    concealed.set_concealed(vec![0..2]);
    assert!(
        concealed
            .view_snapshot_certified()
            .certified_text_hash()
            .is_none()
    );
}

#[test]
fn editing_capacity_formula_boundaries_and_overflow() {
    const CAP_10M: usize = TextEdit::editing_capacity(10 * 1024 * 1024);
    assert_eq!(CAP_10M, 10 * 1024 * 1024 + 1280 * 1024);

    // Below 64 KiB: exact-fit capacity.
    for len in [0usize, 1, 64, 4095, 4096, 64 * 1024 - 1] {
        assert_eq!(
            TextEdit::editing_capacity(len),
            len,
            "len={len} must be exact-fit"
        );
    }

    // At or above 64 KiB: len + max(len / 8, 16 KiB), rounded up to 4 KiB.
    assert_eq!(TextEdit::editing_capacity(64 * 1024), 80 * 1024);
    assert_eq!(TextEdit::editing_capacity(100 * 1024), 116 * 1024);
    assert_eq!(TextEdit::editing_capacity(128 * 1024), 144 * 1024);
    assert_eq!(TextEdit::editing_capacity(128 * 1024 + 1), 148 * 1024);
    assert_eq!(
        TextEdit::editing_capacity(1024 * 1024),
        1024 * 1024 + 128 * 1024
    );
    assert_eq!(
        TextEdit::editing_capacity(10 * 1024 * 1024 + 1),
        10 * 1024 * 1024 + 1284 * 1024,
    );

    // Headroom clamps to isize::MAX whenever len fits; inputs past isize::MAX saturate safely.
    let imax = isize::MAX as usize;
    let near_imax = (imax / 9) * 8;
    let mut prev_cap = 0usize;
    for len in [
        near_imax - 4096,
        near_imax,
        imax - 4096,
        imax - 1,
        imax,
        imax + 1,
        (usize::MAX / 9) * 8,
        usize::MAX - 4096,
        usize::MAX - 4095,
        usize::MAX - 1,
        usize::MAX,
    ] {
        let cap = TextEdit::editing_capacity(len);
        assert!(cap >= len, "len={len} must not wrap");
        assert!(cap >= prev_cap, "len={len} must stay monotonic");
        if len <= imax {
            assert!(cap <= imax, "len={len} must stay <= isize::MAX, got {cap}");
        }
        prev_cap = cap;
    }
    assert_eq!(TextEdit::editing_capacity(near_imax), imax);
    assert_eq!(TextEdit::editing_capacity(imax - 1), imax);
    assert_eq!(TextEdit::editing_capacity(imax), imax);
    assert!(TextEdit::editing_capacity(imax + 1) >= imax + 1);
    assert_eq!(TextEdit::editing_capacity(usize::MAX), usize::MAX);
    assert_eq!(TextEdit::bounded_editing_capacity(imax), imax);
    assert_eq!(TextEdit::bounded_editing_capacity(usize::MAX), usize::MAX);
}

#[test]
fn editing_capacity_preserves_ownership_and_bounds_large_non_secure_growth() {
    // Pre-sized buffer keeps ownership and pointer across construction and in-headroom edit.
    let len = 256 * 1024;
    let cap = TextEdit::editing_capacity(len);
    let mut pre = String::with_capacity(cap);
    pre.push_str(&"a".repeat(len));
    let pre_ptr = pre.as_ptr();
    let mut edit = TextEdit::new(pre);
    assert_eq!((edit.text.as_ptr(), edit.text.capacity()), (pre_ptr, cap));
    edit.set_caret(len / 2);
    edit.insert("x");
    assert_eq!((edit.text.as_ptr(), edit.text.capacity()), (pre_ptr, cap));

    // Already-spacious buffer stays untouched in `new`, `replace_text`, and an in-headroom edit.
    let big_cap = len + 512 * 1024;
    let mut spacious = String::with_capacity(big_cap);
    spacious.push_str(&"b".repeat(len));
    let sp_ptr = spacious.as_ptr();
    edit.replace_text(spacious);
    assert_eq!(
        (edit.text.as_ptr(), edit.text.capacity()),
        (sp_ptr, big_cap)
    );
    edit.insert("y");
    assert_eq!(
        (edit.text.as_ptr(), edit.text.capacity()),
        (sp_ptr, big_cap)
    );

    // Same-length replacement on an exact-fit buffer never reallocates.
    let exact = "c".repeat(len);
    let ex_ptr = exact.as_ptr();
    assert_eq!(exact.capacity(), len);
    let mut same = TextEdit::new(exact);
    same.set_selection(10, 11);
    same.insert("d");
    assert_eq!((same.text.as_ptr(), same.text.capacity()), (ex_ptr, len));

    // Exact-fit 3 MiB model growing by 1 byte uses proportional +1/8 (384 KiB), not +256 KiB cap or 2x.
    let three_mib = 3 * 1024 * 1024;
    let mut large = TextEdit::new("e".repeat(three_mib));
    assert_eq!(large.text.capacity(), three_mib);
    large.insert("!");
    assert_eq!(
        large.text.capacity(),
        TextEdit::editing_capacity(three_mib + 1)
    );
    assert!(large.text.capacity() < three_mib * 2);

    // Crossing the reserve boundary on repeated appends continues using `editing_capacity`.
    let chunk = "k".repeat(32 * 1024);
    let mut growing = TextEdit::new("g".repeat(len));
    for _ in 0..4 {
        let prev_cap = growing.text.capacity();
        growing.insert(&chunk);
        if growing.text.len() > prev_cap {
            assert_eq!(
                growing.text.capacity(),
                TextEdit::editing_capacity(growing.text.len())
            );
        } else {
            assert_eq!(growing.text.capacity(), prev_cap);
        }
    }

    // Single-hunk undo growth reserves `editing_capacity`; subsequent in-place redo/undo keep ptr.
    let mut hist = TextEdit::new("h".repeat(320 * 1024));
    hist.set_selection(0, 64 * 1024);
    hist.insert("");
    hist.text.shrink_to_fit();
    assert_eq!(hist.text.capacity(), 256 * 1024);
    hist.undo();
    assert_eq!(hist.text.len(), 320 * 1024);
    assert_eq!(hist.text.capacity(), TextEdit::editing_capacity(320 * 1024));
    let (h_ptr, h_cap) = (hist.text.as_ptr(), hist.text.capacity());
    hist.redo();
    assert_eq!((hist.text.as_ptr(), hist.text.capacity()), (h_ptr, h_cap));
    hist.undo();
    assert_eq!((hist.text.as_ptr(), hist.text.capacity()), (h_ptr, h_cap));

    // Multi-caret insert rebuilds via `apply_multi_replace_batch` using `editing_capacity`;
    // history records it as a single hunk (`history.rs:317`), so undo/redo reuse the allocation.
    let mut multi = TextEdit::new("m".repeat(len));
    multi.set_caret(0);
    assert!(multi.add_caret(len / 2));
    multi.insert("Z");
    let multi_cap = TextEdit::editing_capacity(len + 2);
    assert_eq!(
        (multi.text.len(), multi.text.capacity()),
        (len + 2, multi_cap)
    );
    let multi_ptr = multi.text.as_ptr();
    multi.undo();
    assert_eq!(multi.text.len(), len);
    assert_eq!(
        (multi.text.as_ptr(), multi.text.capacity()),
        (multi_ptr, multi_cap)
    );
    multi.redo();
    assert_eq!(multi.text.len(), len + 2);
    assert_eq!(
        (multi.text.as_ptr(), multi.text.capacity()),
        (multi_ptr, multi_cap)
    );

    // Genuine multi-hunk undo/redo (disjoint `amend_text` edits) rebuilds with `editing_capacity`.
    let mut bytes = vec![b'a'; len];
    bytes[16] = b'b';
    let orig = String::from_utf8(bytes).expect("ascii");
    let mut mh = TextEdit::new(orig.clone());
    mh.set_selection(0, 1);
    mh.insert("");
    let mut amended = mh.text.clone();
    amended.push_str("XYZ");
    mh.amend_text(amended);
    let edited = mh.text.clone();
    assert_eq!(edited.len(), len + 2);
    assert_eq!(mh.history_len(), (1, 0));
    assert_eq!(mh.history.undo.back().expect("step").extra.len(), 1);
    mh.undo();
    assert_eq!(mh.text, orig);
    assert_eq!(mh.text.capacity(), TextEdit::editing_capacity(len));
    mh.redo();
    assert_eq!(mh.text, edited);
    assert_eq!(mh.text.capacity(), TextEdit::editing_capacity(len + 2));

    // Secure models remain exact-fit on edit.
    let mut sec = TextEdit::new("s".repeat(len)).secure();
    sec.insert("!");
    assert_eq!(sec.text.capacity(), len + 1);
}

#[test]
fn prev_edit_chains_two_consecutive_splices_and_clears_on_bump_or_reset() {
    let mut e = TextEdit::new("0\nmiddle\n");
    assert_eq!(e.prev_edit(), None);
    assert_eq!(e.last_edit(), None);

    e.set_caret(2);
    e.insert("Q");
    let e1 = e.last_edit().expect("first splice recorded");
    assert_eq!(e.prev_edit(), None);

    e.set_selection(0, 1);
    e.insert("X");
    let e2 = e.last_edit().expect("second splice recorded");
    assert_eq!(e.prev_edit(), Some(e1));
    assert_eq!(e1.new_rev, e2.prev_rev);
    assert_eq!(e1.new_hash, e2.prev_hash);

    let snap = e.view_snapshot();
    assert_eq!(snap.prev_edit(), Some(e1));
    assert_eq!(snap.last_edit(), Some(e2));

    e.set_caret(e.text.len());
    e.insert("!");
    let e3 = e.last_edit().expect("third splice recorded");
    assert_eq!(e.prev_edit(), Some(e2));
    assert_ne!(e3, e2);

    e.set_secure(true);
    assert_eq!(e.prev_edit(), None);
    assert_eq!(e.last_edit(), None);
}

#[test]
fn edit_burst_combines_adjacent_splices_into_one_fingerprint_pair_and_last_edit() {
    let base = "0123456789abcdefghijklmnopqrstuvwxyz".repeat(64);
    let mut edit = TextEdit::new(base.clone());
    edit.set_caret(2);
    let rev0 = edit.content_revision();
    let h0 = edit.text_fingerprint().1;
    let _ = TextEdit::take_splice_fingerprint_pairs();

    // 1. 12 adjacent inserts compute 1 fingerprint pair and match a single 12-byte splice range.
    let token = edit.begin_edit_burst().expect("burst starts");
    assert!(edit.begin_edit_burst().is_none(), "nested burst refused");
    for (idx, ch) in "abcdefghijkl".chars().enumerate() {
        edit.insert(&ch.to_string());
        assert_eq!(edit.content_revision(), rev0 + idx as u64 + 1);
        assert!(edit.last_edit().is_none(), "mid-burst last_edit stays None");
        assert!(edit.cached_text_hash().is_none(), "mid-burst cached_text_hash stays None");
        assert!(edit.certified_text_hash().is_none());
    }
    // A clone taken mid-burst does not interfere with the active burst.
    let mut snap = edit.clone();
    snap.insert("!");
    assert!(snap.last_edit().is_some());
    assert_eq!(TextEdit::take_splice_fingerprint_pairs(), 2); // 1 burst entry + 1 clone splice

    edit.finish_edit_burst(token);
    let h12 = edit.text_fingerprint().1;
    assert_eq!(
        edit.last_edit(),
        Some(LastEdit {
            prev_rev: rev0,
            new_rev: rev0 + 12,
            prev_hash: h0,
            new_hash: h12,
            at: 2,
            removed: 0,
            inserted: 12,
        })
    );
    assert_eq!(edit.cached_text_hash(), Some(h12));
    assert_eq!(TextEdit::take_splice_fingerprint_pairs(), 0);

    // 2. Same-text / empty no-op burst hashes zero times and leaves revision and last_edit intact.
    let rev_keep = edit.content_revision();
    let le_keep = edit.last_edit();
    let tok_noop = edit.begin_edit_burst().expect("noop burst");
    edit.insert("");
    edit.set_selection(2, 3);
    edit.insert("a");
    edit.finish_edit_burst(tok_noop);
    assert_eq!(TextEdit::take_splice_fingerprint_pairs(), 0);
    assert_eq!(edit.content_revision(), rev_keep);
    assert_eq!(edit.last_edit(), le_keep);

    // 3. Adjacent insert + delete + backspace compose cleanly, and cancel on insert+backspace.
    let rev_c = edit.content_revision();
    let h_c = edit.text_fingerprint().1;
    edit.set_caret(2);
    let tok_c = edit.begin_edit_burst().expect("compose burst");
    edit.set_selection(2, 5);
    edit.insert("XY"); // (2, 3, 2)
    edit.insert("Z");  // (2, 3, 3)
    edit.set_selection(4, 5);
    edit.insert("");   // (2, 3, 2)
    edit.finish_edit_burst(tok_c);
    assert_eq!(TextEdit::take_splice_fingerprint_pairs(), 1);
    assert_eq!(
        edit.last_edit(),
        Some(LastEdit {
            prev_rev: rev_c,
            new_rev: rev_c + 3,
            prev_hash: h_c,
            new_hash: edit.text_fingerprint().1,
            at: 2,
            removed: 3,
            inserted: 2,
        })
    );

    // 4. Non-adjacent edits inside a burst fall back to last_edit() == None with 1 pair.
    let rev_na = edit.content_revision();
    let tok_na = edit.begin_edit_burst().expect("non-adjacent burst");
    edit.set_caret(0);
    edit.insert("A");
    edit.set_caret(25);
    edit.insert("B");
    edit.finish_edit_burst(tok_na);
    assert_eq!(TextEdit::take_splice_fingerprint_pairs(), 1);
    assert_eq!(edit.content_revision(), rev_na + 2);
    assert!(edit.last_edit().is_none());

    // 5. Early abort via cancel_edit_burst clears thread-local cleanly; next edit records normally.
    let tok_ab = edit.begin_edit_burst().expect("abort burst");
    edit.set_caret(0);
    edit.insert("Q");
    TextEdit::cancel_edit_burst(tok_ab);
    assert!(edit.last_edit().is_none());
    let _ = TextEdit::take_splice_fingerprint_pairs();
    let rev_after = edit.content_revision();
    edit.insert("W");
    assert_eq!(TextEdit::take_splice_fingerprint_pairs(), 1);
    assert_eq!(edit.last_edit().map(|l| (l.prev_rev, l.new_rev, l.at, l.inserted)), Some((rev_after, rev_after + 1, 1, 1)));

    // 6. Out-of-band direct mutation to `edit.text` mid-burst aborts the burst safely.
    let tok_oob = edit.begin_edit_burst().expect("oob burst");
    edit.set_caret(0);
    edit.insert("R");
    edit.text.push('!');
    edit.finish_edit_burst(tok_oob);
    assert!(edit.last_edit().is_none());

    // 7. Secure fields never arm a burst.
    let mut sec = TextEdit::new("secret").secure();
    assert!(sec.begin_edit_burst().is_none());
}

#[test]
#[allow(unsafe_code)]
fn refresh_view_snapshot_grows_wiped_large_empty_buffer_with_guards() {
    let min_cap = SNAPSHOT_GROW_MIN_CAP;
    let max_sf = SNAPSHOT_GROW_MAX_SHORTFALL;
    let ten_mib = 10 * 1024 * 1024;

    // 1. Predicate boundary matrix (raw shortfall `new_len - old_cap` before bounded slack).
    assert!(!can_grow_wiped_snapshot(true, true, min_cap - 1, min_cap));
    assert!(!can_grow_wiped_snapshot(true, true, min_cap, min_cap));
    assert!(!can_grow_wiped_snapshot(false, true, min_cap, min_cap + 1));
    assert!(!can_grow_wiped_snapshot(true, false, min_cap, min_cap + 1));
    assert!(!can_grow_wiped_snapshot(true, true, min_cap, min_cap - 1));
    assert!(can_grow_wiped_snapshot(true, true, min_cap, min_cap + 1));
    assert!(can_grow_wiped_snapshot(true, true, min_cap, min_cap + max_sf));
    assert!(!can_grow_wiped_snapshot(true, true, min_cap, min_cap + max_sf + 1));
    // At 10 MiB, `non_secure_snapshot_capacity(10 MiB + 1)` adds 260 KiB (> 256 KiB after 4 KiB
    // rounding), while the raw shortfall is 1 byte (or 6,149 bytes) and must qualify.
    assert!(can_grow_wiped_snapshot(true, true, ten_mib, ten_mib + 1));
    assert!(can_grow_wiped_snapshot(true, true, ten_mib, ten_mib + 6_149));

    // 2. `wipe` zeroes 100% of a cleared (len == 0) 1 MiB buffer's spare capacity in place.
    let mut cleared = String::with_capacity(min_cap);
    cleared.push_str(&"S".repeat(min_cap));
    cleared.clear();
    assert!(cleared.is_empty());
    let (ptr, cap) = (cleared.as_ptr(), cleared.capacity());
    wipe(&mut cleared);
    assert!(cleared.is_empty() && cleared.capacity() == cap && cleared.as_ptr() == ptr);
    // SAFETY: `wipe` wrote volatile zeros across `0..cap` of the live `String` allocation.
    assert!(unsafe { std::slice::from_raw_parts(ptr, cap) }.iter().all(|&b| b == 0));

    // 3. Parked pooled 1 MiB buffer growing by 1 B and 256 KiB (both uncertified & certified).
    for (extra, certify) in [(1usize, false), (1, true), (max_sf, false), (max_sf, true)] {
        let mut edit = TextEdit::new("S".repeat(min_cap));
        let mut dst = edit.view_snapshot();
        assert_eq!(dst.text.capacity(), min_cap);
        assert!(dst.reset_for_non_secure_pool());
        assert!(dst.text.len() == min_cap && dst.text.capacity() == min_cap);
        edit.set_caret(0);
        edit.insert(&"Q".repeat(extra));
        edit.set_selection(2, 7);
        let want_cap = non_secure_snapshot_capacity(edit.text.len());
        if certify {
            edit.refresh_view_snapshot_certified_into(&mut dst);
            assert_eq!(dst.certified_text_hash(), Some(TextEdit::hash_bytes(edit.text.as_bytes())));
        } else {
            edit.refresh_view_snapshot_into(&mut dst);
            assert!(dst.certified_text_hash().is_none());
        }
        assert_eq!(dst.text, edit.text);
        assert_eq!((dst.anchor, dst.focus), (edit.anchor, edit.focus));
        assert!(dst.text.capacity() >= want_cap, "extra={extra}: cap {} < {want_cap}", dst.text.capacity());
        assert_eq!(dst.text.capacity(), want_cap, "extra={extra}: expected reserve_exact capacity");
    }

    // 4. Shortfall > 256 KiB, cap < 1 MiB, and non-pooled non-empty dst take the fresh replace path
    //    (old allocation stays live until after `String::with_capacity`, so ptr strictly differs).
    for (base_cap, extra, clear_first) in [
        (min_cap, max_sf + 1, true),
        (min_cap - 1, 1, true),
        (min_cap, 1, false),
    ] {
        let mut edit = TextEdit::new("A".repeat(base_cap));
        let mut dst = edit.view_snapshot();
        if clear_first {
            assert!(dst.reset_for_non_secure_pool());
        }
        let old_ptr = dst.text.as_ptr();
        edit.insert(&"B".repeat(extra));
        edit.refresh_view_snapshot_into(&mut dst);
        assert_ne!(dst.text.as_ptr(), old_ptr, "base={base_cap} extra={extra} clear={clear_first}");
        assert_eq!(dst.text, edit.text);
        assert_eq!(dst.text.capacity(), non_secure_snapshot_capacity(edit.text.len()));
    }

    // 5. Secure source/destination keep the early return untouched; exact-fit and shrink unchanged.
    let mut sec = TextEdit::new("S".repeat(min_cap + 4)).secure();
    let mut dst_plain = TextEdit::new("P".repeat(min_cap));
    assert!(dst_plain.reset_for_non_secure_pool());
    let plain_ptr = dst_plain.text.as_ptr();
    sec.refresh_view_snapshot_into(&mut dst_plain);
    assert!(dst_plain.is_secure() && dst_plain.certified_text_hash().is_none());
    assert_ne!(dst_plain.text.as_ptr(), plain_ptr);
    let mut dst_sec = TextEdit::new("X".repeat(min_cap)).secure();
    let sec_ptr = dst_sec.text.as_ptr();
    sec.set_secure(false);
    sec.refresh_view_snapshot_into(&mut dst_sec);
    assert!(!dst_sec.is_secure() && dst_sec.text == sec.text && dst_sec.text.as_ptr() != sec_ptr);

    let mut exact = TextEdit::new("E".repeat(min_cap));
    let mut exact_dst = exact.view_snapshot();
    assert!(exact_dst.reset_for_non_secure_pool());
    let exact_ptr = exact_dst.text.as_ptr();
    exact.refresh_view_snapshot_into(&mut exact_dst);
    assert_eq!((exact_dst.text.as_ptr(), exact_dst.text.capacity()), (exact_ptr, min_cap));
    exact.replace_text("tiny");
    exact.refresh_view_snapshot_into(&mut exact_dst);
    assert_eq!(exact_dst.text.capacity(), 4096);
    exact.replace_text("");
    exact.refresh_view_snapshot_into(&mut exact_dst);
    assert_eq!(exact_dst.text.capacity(), 4096);
    exact.replace_text(&"z".repeat(200 * 1024));
    exact.refresh_view_snapshot_into(&mut exact_dst);
    assert!(exact_dst.text.capacity() >= 200 * 1024);
    exact.replace_text("");
    exact.refresh_view_snapshot_into(&mut exact_dst);
    assert_eq!(exact_dst.text.capacity(), 0);
    assert!(exact_dst.text.is_empty());
}

#[test]
fn parked_pool_reset_retains_text_and_refresh_reuses_unchanged_bytes() {
    let mut edit = TextEdit::new("aXXd");
    edit.set_selection(1, 3);
    edit.insert("bc");
    edit.focused = true;
    assert_eq!(edit.text, "abcd");
    assert!(edit.content_revision() > 0 && edit.last_edit().is_some());
    let h_abcd = TextEdit::hash_bytes(b"abcd");

    let mut dst = edit.view_snapshot_certified();
    let (ptr, cap) = (dst.text.as_ptr(), dst.text.capacity());
    assert_eq!(dst.certified_text_hash(), Some(h_abcd));
    assert!(!dst.content_rev.is_pooled());

    // Non-secure pool reset keeps text bytes and capacity while clearing state and certified hash.
    assert!(dst.reset_for_non_secure_pool());
    assert!(dst.content_rev.is_pooled());
    assert_eq!((dst.text.as_str(), dst.text.as_ptr(), dst.text.capacity()), ("abcd", ptr, cap));
    assert_eq!(dst.certified_text_hash(), None);
    assert_eq!((dst.anchor, dst.focus, dst.focused, dst.content_revision()), (0, 0, false, 0));
    assert!(dst.last_edit().is_none() && dst.prev_edit().is_none());

    // Certified refresh with identical bytes keeps allocation, text, and certified hash, and
    // restores all metadata fields from `edit`.
    edit.refresh_view_snapshot_certified_into(&mut dst);
    assert!(!dst.content_rev.is_pooled());
    assert_eq!((dst.text.as_str(), dst.text.as_ptr(), dst.text.capacity()), ("abcd", ptr, cap));
    assert_eq!(dst.certified_text_hash(), Some(h_abcd));
    assert_eq!(dst.content_revision(), edit.content_revision());
    assert_eq!((dst.anchor, dst.focus, dst.focused), (edit.anchor, edit.focus, true));

    // Uncertified refresh strips certification even when reusing matching certified bytes.
    edit.refresh_view_snapshot_into(&mut dst);
    assert_eq!((dst.text.as_ptr(), dst.text.capacity()), (ptr, cap));
    assert_eq!(dst.certified_text_hash(), None);

    // Certified refresh on an uncertified matching buffer computes and stamps the hash in place.
    edit.refresh_view_snapshot_certified_into(&mut dst);
    assert_eq!((dst.text.as_ptr(), dst.text.capacity()), (ptr, cap));
    assert_eq!(dst.certified_text_hash(), Some(h_abcd));

    // In-place same-length mutation on `edit` is detected and rehashed into the same allocation.
    edit.text.replace_range(2..3, "x");
    let h_abxd = TextEdit::hash_bytes(b"abxd");
    assert_ne!(h_abxd, h_abcd);
    edit.refresh_view_snapshot_certified_into(&mut dst);
    assert_eq!((dst.text.as_str(), dst.text.as_ptr(), dst.text.capacity()), ("abxd", ptr, cap));
    assert_eq!(dst.certified_text_hash(), Some(h_abxd));

    // Same-length in-place mutation of a certified `dst` must never yield a stale hash, either on
    // a direct refresh or after `reset_for_non_secure_pool` (when `edit` matches the new bytes).
    dst.text.replace_range(2..3, "y");
    edit.text.replace_range(2..3, "y");
    let h_abyd = TextEdit::hash_bytes(b"abyd");
    assert_ne!(h_abyd, h_abxd);
    edit.refresh_view_snapshot_certified_into(&mut dst);
    assert_eq!((dst.text.as_ptr(), dst.certified_text_hash()), (ptr, Some(h_abyd)));

    dst.text.replace_range(2..3, "z");
    assert!(dst.reset_for_non_secure_pool());
    assert_eq!(dst.certified_text_hash(), None);
    edit.text.replace_range(2..3, "z");
    let h_abzd = TextEdit::hash_bytes(b"abzd");
    assert_ne!(h_abzd, h_abyd);
    edit.refresh_view_snapshot_certified_into(&mut dst);
    assert_eq!((dst.text.as_ptr(), dst.certified_text_hash()), (ptr, Some(h_abzd)));

    // Chunked (> 32 KiB) fused equality + hash matches full hash and catches a tail mismatch.
    let mut big = TextEdit::new("m".repeat(40 * 1024));
    let mut big_dst = big.view_snapshot_certified();
    let big_ptr = big_dst.text.as_ptr();
    assert!(big_dst.reset_for_non_secure_pool());
    big.refresh_view_snapshot_certified_into(&mut big_dst);
    assert_eq!((big_dst.text.as_ptr(), big_dst.certified_text_hash()), (big_ptr, Some(TextEdit::hash_bytes(big.text.as_bytes()))));
    let tail = big.text.len() - 1;
    big.text.replace_range(tail..=tail, "n");
    big.refresh_view_snapshot_certified_into(&mut big_dst);
    assert_eq!((big_dst.text.as_ptr(), big_dst.certified_text_hash()), (big_ptr, Some(TextEdit::hash_bytes(big.text.as_bytes()))));

    // Non-direct-display model with matching bytes keeps allocation but clears certification.
    edit.set_concealed(vec![0..1]);
    edit.refresh_view_snapshot_certified_into(&mut dst);
    assert_eq!((dst.text.as_ptr(), dst.text.capacity()), (ptr, cap));
    assert_eq!(dst.certified_text_hash(), None);

    // Secure snapshot refuses pool reset without modification; caller drop wipes it.
    let mut sec = TextEdit::new("abcd").secure();
    assert!(!sec.reset_for_non_secure_pool());
    assert_eq!(sec.text, "abcd");
}
