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

    // `reset_for_non_secure_pool` clears text while preserving capacity for plain snapshots.
    assert!(dst.reset_for_non_secure_pool());
    assert!(dst.text.is_empty());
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
