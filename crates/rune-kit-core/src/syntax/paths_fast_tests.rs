use super::{
    FrontCodedRef, KEY_BLOCK_SIZE, KEY_SUFFIX_ESCAPE, MAX_KEY_LEN, NON_CODE_COUNT, PATH_COUNT,
    PATH_UPPER_END, PATH_UPPER_START, PATH_VAL_BLOCK_OFFS, PATH_VAL_COUNT, PATH_VAL_LENS,
    PATH_VALS_POOL, PackedFrontCoded, VAL_BLOCK_SIZE, front_coded_suffix_len, is_code_extension,
    lang_for_path, lookup_lower, lookup_name, non_code_keys, pack_front_coded, path_keys, path_val,
    val_by_id,
};

const FNV_OFFSET_BASIS: u64 = 0xCBF2_9CE4_8422_2325;
const FNV_PRIME: u64 = 0x0100_0000_01B3;

/// FNV-1a 64-bit digest over all 357 `(key, 0x00, value, 0x00)` pairs in `PATH_KEYS`.
const EXPECTED_PATHS_FNV1A: u64 = 0x3F12_1281_390B_E578;

/// FNV-1a 64-bit digest over all 187 `(ext, 0x00)` entries in `NON_CODE`.
const EXPECTED_NON_CODE_FNV1A: u64 = 0x139E_F5AF_A7A5_4C78;

fn fnv_update(mut hash: u64, bytes: &[u8]) -> u64 {
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(FNV_PRIME);
    }
    hash
}

fn assert_front_coded_layout(name: &str, table: FrontCodedRef<'_>) {
    let count = table.headers.len();
    assert_eq!(table.block_offs.len(), count.div_ceil(KEY_BLOCK_SIZE), "{name} block count");
    assert_eq!(table.block_offs[0], 0, "{name} first block must start at 0");
    let mut pos = 0usize;
    let mut prev_len = 0usize;
    let mut buf = [0u8; MAX_KEY_LEN];
    let mut prev = [0u8; MAX_KEY_LEN];
    for (block, &block_off) in table.block_offs.iter().enumerate() {
        assert_eq!(usize::from(block_off), pos, "{name} block {block} offset drift");
        let start_idx = block * KEY_BLOCK_SIZE;
        let end_idx = (start_idx + KEY_BLOCK_SIZE).min(count);
        for idx in start_idx..end_idx {
            let (shared, suffix_len, suffix_start) = table.decode_span(idx, pos);
            assert!(shared <= 15, "{name} shared prefix overflow at {idx}");
            assert!(suffix_len >= 1, "{name} empty suffix at {idx}");
            let len = shared + suffix_len;
            assert!(len <= MAX_KEY_LEN, "{name} key length overflow at {idx}");
            let suffix_end = suffix_start + suffix_len;
            assert!(suffix_end <= table.suffixes.len(), "{name} suffix out of bounds at {idx}");
            if idx == start_idx {
                assert_eq!(shared, 0, "{name} block {block} head must restart at shared=0");
            } else {
                assert!(shared <= prev_len, "{name} shared exceeds prev at {idx}");
            }
            buf[shared..len].copy_from_slice(&table.suffixes[suffix_start..suffix_end]);
            pos = suffix_end;
            if idx == start_idx {
                assert_eq!(table.block_first(block), &buf[..len], "{name} block_first {block}");
            }
            if idx > 0 {
                assert!(&prev[..prev_len] < &buf[..len], "{name} out of order at {idx}");
            }
            assert_eq!(table.find(&buf[..len]), Some(idx), "{name} find mismatch at {idx}");
            prev[..len].copy_from_slice(&buf[..len]);
            prev_len = len;
        }
    }
    assert_eq!(pos, table.suffixes.len(), "{name} trailing suffix bytes");
}

#[test]
fn digests_and_block_layout_match_origin() {
    let paths = path_keys();
    let non_code = non_code_keys();
    assert_front_coded_layout("PATH_KEYS", paths);
    assert_front_coded_layout("NON_CODE_KEYS", non_code);

    let mut buf = [0u8; MAX_KEY_LEN];
    let mut paths_hash = FNV_OFFSET_BASIS;
    for idx in 0..PATH_COUNT {
        let len = paths.decode_at(idx, &mut buf);
        paths_hash = fnv_update(paths_hash, &buf[..len]);
        paths_hash = fnv_update(paths_hash, &[0]);
        paths_hash = fnv_update(paths_hash, path_val(idx).as_bytes());
        paths_hash = fnv_update(paths_hash, &[0]);
    }
    assert_eq!(paths_hash, EXPECTED_PATHS_FNV1A, "PATH_KEYS digest drifted");

    let mut nc_hash = FNV_OFFSET_BASIS;
    for idx in 0..NON_CODE_COUNT {
        let len = non_code.decode_at(idx, &mut buf);
        nc_hash = fnv_update(nc_hash, &buf[..len]);
        nc_hash = fnv_update(nc_hash, &[0]);
    }
    assert_eq!(nc_hash, EXPECTED_NON_CODE_FNV1A, "NON_CODE_KEYS digest drifted");
}

#[test]
fn val_checkpoints_and_boundaries() {
    assert_eq!(val_by_id(0), "");
    let mut running = 0usize;
    for (slot, &len_u8) in PATH_VAL_LENS.iter().enumerate() {
        let len = usize::from(len_u8);
        assert!(len >= 1, "zero-length value at slot {slot}");
        if slot % VAL_BLOCK_SIZE == 0 {
            assert_eq!(
                usize::from(PATH_VAL_BLOCK_OFFS[slot / VAL_BLOCK_SIZE]),
                running,
                "value checkpoint drift at slot {slot}"
            );
        }
        let s = val_by_id(slot + 1);
        assert_eq!(s.len(), len);
        assert_eq!(s, &PATH_VALS_POOL[running..running + len]);
        running += len;
    }
    assert_eq!(running, PATH_VALS_POOL.len());
    assert_eq!(PATH_VAL_LENS.len() + 1, PATH_VAL_COUNT);
}

#[test]
fn front_coded_escape_and_shared_clamp_round_trip() {
    const POOL: &str = concat!(
        "0123456789abcdef",
        "0123456789abcdeg",
        "123456789abcdef",
        "aaaaaaaaaaaaaaaaa111",
        "aaaaaaaaaaaaaaaaa222",
        "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
    );
    const OFFS: [u16; 7] = [0, 16, 32, 47, 67, 87, 119];
    const SUF_LEN: usize = front_coded_suffix_len(POOL.as_bytes(), &OFFS, 6);
    const PACKED: PackedFrontCoded<6, SUF_LEN, 1> = pack_front_coded(POOL.as_bytes(), &OFFS);

    let packed = PACKED;
    assert_eq!(SUF_LEN, 92);
    assert_eq!(usize::from(packed.headers[0]) & KEY_SUFFIX_ESCAPE, KEY_SUFFIX_ESCAPE);
    assert_eq!(packed.suffixes[0], 16);
    assert_eq!(packed.headers[1], 15 << 4);
    assert_eq!(packed.headers[2], 14);
    assert_eq!(usize::from(packed.headers[3]) & KEY_SUFFIX_ESCAPE, KEY_SUFFIX_ESCAPE);
    assert_eq!(packed.headers[4], (15 << 4) | 4);
    assert_eq!(usize::from(packed.headers[5]) & KEY_SUFFIX_ESCAPE, KEY_SUFFIX_ESCAPE);

    let table = FrontCodedRef {
        headers: &packed.headers,
        suffixes: &packed.suffixes,
        block_offs: &packed.block_offs,
    };
    assert_front_coded_layout("SYNTH", table);
    for (i, pair) in OFFS.windows(2).enumerate() {
        let key = &POOL.as_bytes()[usize::from(pair[0])..usize::from(pair[1])];
        assert_eq!(table.find(key), Some(i));
    }
    assert_eq!(table.find(b"0123456789abcdee"), None);
    assert_eq!(table.find(b"0123456789abcdeh"), None);
    assert_eq!(table.find(b"aaaaaaaaaaaaaaaaa112"), None);
    assert_eq!(table.find(b"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbc"), None);
}

#[test]
fn lookup_edges_lengths_and_case_folding() {
    let long_alpha = "a".repeat(MAX_KEY_LEN + 1);
    let long_digits = "9".repeat(MAX_KEY_LEN + 4);
    let long_backup = format!("{long_alpha}~");
    assert_eq!(lookup_name(""), None);
    assert_eq!(lookup_name(&long_alpha), None);
    assert_eq!(lookup_lower(""), None);
    assert_eq!(lookup_lower(&long_alpha), None);
    assert!(is_code_extension(&long_alpha));
    assert!(!is_code_extension(&long_digits));
    assert!(!is_code_extension(&long_backup));

    // Boundaries around block 0, trailing emoji key, and uppercase fallback range.
    assert_eq!(lookup_name("0"), None);
    assert_eq!(lookup_name("1c"), Some("bsl"));
    assert_eq!(lookup_name("1d"), None);
    assert_eq!(lookup_name("\u{1F525}"), Some("python"));
    assert_eq!(lookup_lower("\u{1F525}"), Some("python"));
    assert_eq!(lookup_name("\u{1F526}"), None);
    assert_eq!(lang_for_path("src/main.\u{1F525}"), Some("python"));
    assert_eq!(lang_for_path(".env.production"), None);
    assert_eq!(lang_for_path("dir\\subdir\\App.COMPONENT.TS"), Some("angular-ts"));
    assert_eq!(lang_for_path("LICENSE.MIT"), None);
    assert_eq!(lang_for_path("dir/"), None);

    let paths = path_keys();
    let mut buf = [0u8; MAX_KEY_LEN];
    for idx in PATH_UPPER_START..PATH_UPPER_END {
        let len = paths.decode_at(idx, &mut buf);
        let key = core::str::from_utf8(&buf[..len]).expect("upper key is UTF-8");
        if len > 1 {
            let expected = Some(path_val(idx));
            assert_eq!(lookup_name(&key.to_ascii_lowercase()), expected, "lower {key}");
            assert_eq!(lookup_name(&key.to_ascii_uppercase()), expected, "upper {key}");
        }
    }
}
