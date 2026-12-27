use super::*;

#[test]
fn hint_content_hash_rejects_stale_preedit_on_reused_buffer() {
    clear_edit_hints();
    let mut buf = String::from("。\n本籍");
    let ptr = buf.as_ptr().addr();
    let len = buf.len();
    let base_hash = fx_hash_bytes("。\n".as_bytes());
    let first_hash = fx_hash_bytes(buf.as_bytes());

    note_preedit_hint(ptr, len, 42, 1, base_hash, (first_hash, 4, 0, 6), None);
    assert_eq!(hint_content_hash(&buf), Some(first_hash));

    // Overwrite in place with a different preedit of the exact same UTF-8 byte length.
    buf.clear();
    buf.push_str("。\n本機");
    assert_eq!(buf.as_ptr().addr(), ptr);
    assert_eq!(buf.len(), len);
    assert_ne!(fx_hash_bytes(buf.as_bytes()), first_hash);
    assert_eq!(hint_content_hash(&buf), None);

    // Re-registering the updated preedit restores the certified hash.
    let second_hash = fx_hash_bytes(buf.as_bytes());
    note_preedit_hint(ptr, len, 42, 1, base_hash, (second_hash, 4, 0, 6), None);
    assert_eq!(hint_content_hash(&buf), Some(second_hash));
    clear_edit_hints();
}

#[test]
fn hint_content_hash_rejects_stale_edit_hint_on_reused_buffer() {
    clear_edit_hints();
    let mut buf = String::from("line 1\nalpha");
    let ptr = buf.as_ptr().addr();
    let len = buf.len();
    let first_hash = fx_hash_bytes(buf.as_bytes());

    note_edit_hint(ptr, len, 7, 1, first_hash, None);
    assert_eq!(hint_content_hash(&buf), Some(first_hash));

    buf.clear();
    buf.push_str("line 1\nbravo");
    assert_eq!(buf.as_ptr().addr(), ptr);
    assert_eq!(buf.len(), len);
    assert_eq!(hint_content_hash(&buf), None);
    clear_edit_hints();
}
