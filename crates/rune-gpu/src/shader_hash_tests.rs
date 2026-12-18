use super::{short_hash, source_hash, variant_key};

#[test]
fn variant_key_empty_returns_short_hash() {
    let hash = source_hash("fn empty() {}");
    assert_eq!(variant_key(&hash, &[]), short_hash(&hash));
}

#[test]
fn variant_key_sorts_above_heapsort_threshold() {
    let hash = source_hash("fn many() {}");
    let names: Vec<String> = (0..28_usize).map(|i| format!("c{i:02}")).collect();
    let reversed: Vec<(&str, f64)> = (0..28_usize)
        .rev()
        .map(|i| (names[i].as_str(), i as f64))
        .collect();
    let interleaved: Vec<(&str, f64)> = (0..28_usize)
        .map(|i| {
            let idx = (i * 11 + 5) % 28;
            (names[idx].as_str(), idx as f64)
        })
        .collect();
    let expected_suffix = (0..28_usize)
        .map(|i| format!("c{i:02}={i}"))
        .collect::<Vec<_>>()
        .join(",");
    let expected = format!("{}|{expected_suffix}", short_hash(&hash));

    assert_eq!(variant_key(&hash, &reversed), expected);
    assert_eq!(variant_key(&hash, &interleaved), expected);
}

#[test]
fn variant_key_duplicates_keep_last_value_above_heapsort_threshold() {
    let hash = source_hash("fn dups() {}");
    let names: Vec<String> = (0..16_usize).map(|i| format!("k{i:02}")).collect();
    let mut entries: Vec<(&str, f64)> = Vec::new();
    for i in (0..16_usize).rev() {
        entries.push((names[i].as_str(), (100 + i) as f64));
    }
    entries.push(("ALPHA", 1.0));
    entries.push(("DUP", 10.0));
    entries.push(("ZERO", 7.0));
    entries.push(("DUP", 20.0));
    entries.push(("ALPHA", 2.0));
    entries.push(("ZERO", 0.0));
    for i in 0..16_usize {
        let idx = (i * 5 + 3) % 16;
        entries.push((names[idx].as_str(), idx as f64));
    }
    entries.push(("DUP", 30.0));
    entries.push(("ALPHA", -2.5));
    entries.push(("ZERO", -0.0));
    assert_eq!(entries.len(), 41);

    let mut canonical: Vec<(&str, f64)> = vec![("ALPHA", -2.5), ("DUP", 30.0), ("ZERO", 0.0)];
    for (i, name) in names.iter().enumerate() {
        canonical.push((name.as_str(), i as f64));
    }
    let key = variant_key(&hash, &entries);
    assert_eq!(key, variant_key(&hash, &canonical));
    assert!(key.starts_with(&format!(
        "{}|ALPHA=-2.5,DUP=30,ZERO=0,k00=0,",
        short_hash(&hash)
    )));

    let all_same: Vec<(&str, f64)> = (0..26_usize).map(|i| ("SAME", i as f64)).collect();
    assert_eq!(
        variant_key(&hash, &all_same),
        format!("{}|SAME=25", short_hash(&hash))
    );
}

#[test]
fn variant_key_canonicalizes_signed_zero() {
    let hash = source_hash("fn zeros() {}");
    let neg = variant_key(&hash, &[("B", -0.0), ("A", 1.5)]);
    let pos = variant_key(&hash, &[("A", 1.5), ("B", 0.0)]);
    assert_eq!(neg, pos);
    assert_eq!(neg, format!("{}|A=1.5,B=0", short_hash(&hash)));

    let dup_neg = variant_key(&hash, &[("Z", 4.0), ("Z", -0.0)]);
    let dup_pos = variant_key(&hash, &[("Z", 4.0), ("Z", 0.0)]);
    assert_eq!(dup_neg, dup_pos);
    assert_eq!(dup_neg, format!("{}|Z=0", short_hash(&hash)));
}
