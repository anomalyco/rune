//! Parity and boundary tests for block-16 packed alias and token tables.

use super::{
    ALIAS_BLOCK_COUNT, ALIAS_BLOCK_OFFS, ALIAS_COUNT, ALIAS_IDS, ALIAS_LENS, ALIAS_OFFS,
    ALIAS_POOL, BLOCK_SIZE, MAX_ALIAS_LEN, MAX_TOKEN_LEN, NAME_ALIAS_IDX, NAME_COUNT,
    TOKEN_BLOCK_COUNT, TOKEN_BLOCK_OFFS, TOKEN_COUNT, TOKEN_LENS, TOKEN_OFFS, TOKEN_POOL,
    alias_name, aliases, lookup_alias_ignore_ascii_case, lookup_token, name, token,
};

fn raw_slice(pool: &'static str, offs: &[u16], idx: usize) -> &'static str {
    let start = usize::from(offs[idx]);
    let end = usize::from(offs[idx + 1]);
    &pool[start..end]
}

fn mixed_ascii_case(s: &str, parity: usize) -> String {
    s.bytes()
        .enumerate()
        .map(|(i, b)| {
            let folded =
                if i % 2 == parity { b.to_ascii_uppercase() } else { b.to_ascii_lowercase() };
            char::from(folded)
        })
        .collect()
}

fn is_known_alias(candidate: &str) -> bool {
    (0..ALIAS_COUNT).any(|i| raw_slice(ALIAS_POOL, &ALIAS_OFFS, i) == candidate)
}

#[test]
fn block_index_layout_matches_flat_offsets() {
    assert_eq!(BLOCK_SIZE, 16);
    assert_eq!(ALIAS_BLOCK_COUNT, 28);
    assert_eq!(TOKEN_BLOCK_COUNT, 5);
    assert_eq!(ALIAS_BLOCK_OFFS.len(), ALIAS_BLOCK_COUNT);
    assert_eq!(ALIAS_LENS.len(), ALIAS_COUNT);
    assert_eq!(TOKEN_BLOCK_OFFS.len(), TOKEN_BLOCK_COUNT);
    assert_eq!(TOKEN_LENS.len(), TOKEN_COUNT);
    assert_eq!(MAX_ALIAS_LEN, 18);
    assert_eq!(MAX_TOKEN_LEN, 26);

    for b in 0..ALIAS_BLOCK_COUNT {
        assert_eq!(ALIAS_BLOCK_OFFS[b], ALIAS_OFFS[b * BLOCK_SIZE], "alias block {b}");
    }
    let mut max_alias = 0usize;
    for i in 0..ALIAS_COUNT {
        let want = raw_slice(ALIAS_POOL, &ALIAS_OFFS, i);
        assert_eq!(usize::from(ALIAS_LENS[i]), want.len(), "alias len {i}");
        assert_eq!(alias_name(i), want, "alias_name({i})");
        max_alias = max_alias.max(want.len());
        if i > 0 {
            assert!(raw_slice(ALIAS_POOL, &ALIAS_OFFS, i - 1) < want, "alias order at {i}");
        }
    }
    assert_eq!(max_alias, MAX_ALIAS_LEN);

    for b in 0..TOKEN_BLOCK_COUNT {
        assert_eq!(TOKEN_BLOCK_OFFS[b], TOKEN_OFFS[b * BLOCK_SIZE], "token block {b}");
    }
    let mut max_token = 0usize;
    for i in 0..TOKEN_COUNT {
        let want = raw_slice(TOKEN_POOL, &TOKEN_OFFS, i);
        assert_eq!(usize::from(TOKEN_LENS[i]), want.len(), "token len {i}");
        assert_eq!(token(i), want, "token({i})");
        max_token = max_token.max(want.len());
    }
    assert_eq!(max_token, MAX_TOKEN_LEN);
}

#[test]
fn alias_lookup_case_variants_and_block_boundaries() {
    for i in 0..ALIAS_COUNT {
        let key = raw_slice(ALIAS_POOL, &ALIAS_OFFS, i);
        let want = Some(ALIAS_IDS[i]);
        assert_eq!(lookup_alias_ignore_ascii_case(key), want, "lower {key:?}");
        assert_eq!(
            lookup_alias_ignore_ascii_case(&key.to_ascii_uppercase()),
            want,
            "upper {key:?}",
        );
        assert_eq!(lookup_alias_ignore_ascii_case(&mixed_ascii_case(key, 0)), want, "m0 {key:?}");
        assert_eq!(lookup_alias_ignore_ascii_case(&mixed_ascii_case(key, 1)), want, "m1 {key:?}");
    }

    let boundaries = [0usize, 15, 16, 17, 31, 32, 431, 432, 433, 446];
    for idx in boundaries {
        let key = raw_slice(ALIAS_POOL, &ALIAS_OFFS, idx);
        let want = Some(ALIAS_IDS[idx]);
        assert_eq!(alias_name(idx), key, "boundary alias_name({idx})");
        assert_eq!(lookup_alias_ignore_ascii_case(key), want, "boundary {idx}");
        assert_eq!(
            lookup_alias_ignore_ascii_case(&key.to_ascii_uppercase()),
            want,
            "boundary upper {idx}",
        );
    }

    for b in 0..ALIAS_BLOCK_COUNT {
        let head = b * BLOCK_SIZE;
        let tail = (head + BLOCK_SIZE).min(ALIAS_COUNT) - 1;
        assert_eq!(
            lookup_alias_ignore_ascii_case(raw_slice(ALIAS_POOL, &ALIAS_OFFS, head)),
            Some(ALIAS_IDS[head]),
            "block {b} head",
        );
        assert_eq!(
            lookup_alias_ignore_ascii_case(raw_slice(ALIAS_POOL, &ALIAS_OFFS, tail)),
            Some(ALIAS_IDS[tail]),
            "block {b} tail",
        );
    }
}

#[test]
fn alias_lookup_rejects_out_of_range_and_neighbor_misses() {
    let too_long = "a".repeat(MAX_ALIAS_LEN + 1);
    let max_len_miss = "z".repeat(MAX_ALIAS_LEN);
    let max_len_hit = "FORTRAN-FIXED-FORM";
    assert_eq!(max_len_hit.len(), MAX_ALIAS_LEN);
    assert!(lookup_alias_ignore_ascii_case(max_len_hit).is_some());

    let misses = [
        "", "!", "0", "1", "1b", "zzz", "zsi", "~", "\x7f", "résumé", "日本語",
        too_long.as_str(), max_len_miss.as_str(),
    ];
    for miss in misses {
        assert_eq!(lookup_alias_ignore_ascii_case(miss), None, "expected miss for {miss:?}");
    }

    let mut scratch = String::with_capacity(MAX_ALIAS_LEN + 1);
    for i in 0..ALIAS_COUNT {
        let key = raw_slice(ALIAS_POOL, &ALIAS_OFFS, i);
        let bytes = key.as_bytes();
        let last = bytes[bytes.len() - 1];
        for delta in [-1i8, 1i8] {
            let next = last.wrapping_add_signed(delta);
            if next.is_ascii_graphic() {
                scratch.clear();
                scratch.push_str(&key[..key.len() - 1]);
                scratch.push(char::from(next));
                if !is_known_alias(&scratch.to_ascii_lowercase()) {
                    assert_eq!(
                        lookup_alias_ignore_ascii_case(&scratch),
                        None,
                        "neighbor {scratch:?}",
                    );
                    assert_eq!(
                        lookup_alias_ignore_ascii_case(&scratch.to_ascii_uppercase()),
                        None,
                        "neighbor upper {scratch:?}",
                    );
                }
            }
        }
        scratch.clear();
        scratch.push_str(key);
        scratch.push('!');
        assert_eq!(lookup_alias_ignore_ascii_case(&scratch), None, "suffix {scratch:?}");
    }
}

#[test]
fn aliases_iterator_and_canonical_names_match_offsets() {
    let entries: Vec<(&'static str, u8)> = aliases().collect();
    assert_eq!(entries.len(), ALIAS_COUNT);
    for (i, (alias, id)) in entries.into_iter().enumerate() {
        assert_eq!(alias, raw_slice(ALIAS_POOL, &ALIAS_OFFS, i), "aliases[{i}]");
        assert_eq!(id, ALIAS_IDS[i], "aliases id[{i}]");
    }

    for id in 0..NAME_COUNT {
        let alias_idx = usize::from(NAME_ALIAS_IDX[id]);
        assert_eq!(name(id), raw_slice(ALIAS_POOL, &ALIAS_OFFS, alias_idx), "name({id})");
    }
}

#[test]
fn token_lookup_round_trip_and_misses() {
    for id in 0..TOKEN_COUNT {
        let want = raw_slice(TOKEN_POOL, &TOKEN_OFFS, id);
        assert_eq!(token(id), want, "token({id})");
        assert_eq!(lookup_token(want), Some(id as u8), "lookup_token({want:?})");
        assert_eq!(lookup_token(&want.to_ascii_uppercase()), None, "upper token {want:?}");
    }

    let too_long = "a".repeat(MAX_TOKEN_LEN + 1);
    let max_len_miss = "z".repeat(MAX_TOKEN_LEN);
    let max_len_hit = "punctuation.delimiter.html";
    assert_eq!(max_len_hit.len(), MAX_TOKEN_LEN);
    assert!(lookup_token(max_len_hit).is_some());

    let misses = [
        "", "!", "non", "none.", "none!", "keyword.", "keyword.unknown",
        "foregroun", "foregrounds", "~", too_long.as_str(), max_len_miss.as_str(),
    ];
    for miss in misses {
        assert_eq!(lookup_token(miss), None, "expected token miss for {miss:?}");
    }
}
