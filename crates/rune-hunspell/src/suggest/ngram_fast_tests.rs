//! Differential and edge-case tests for the first-byte `.dic` index, clean-line `parse_dic_line`
//! slicing, upper-bound-pruned `ngram_3`, ASCII byte scoring, `FlagSet`, and Phase-2B affix
//! precomputation (`#![no_std]` + `alloc`).

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use super::MAX_NGRAM_ROOTS;
use super::MAX_SUGGEST_CHARS;
use super::score::FlagSet;
use super::score::NeedleNgrams;
use super::score::NgramScorer;
use super::score::ascii_bits_to_mask64;
use super::score::ascii_lower_bits;
use super::score::char_bit;
use super::score::fold_lowercase;
use super::score::insert_top;
use super::score::lcs_len;
use super::score::ngram_3;
use super::score::ngram_3_ascii_above;
use super::score::ngram_3_chars_ascii_hay;
use super::score::ngram_3_chars_bounded;
use super::score::ngram_len_upper_bound;
use super::score::ngram_penalty;
use super::score::ngram_unigram_upper_bound;
use crate::Dictionary;
use crate::FlagMode;
use crate::dic::WordList;
use crate::dic::parse_dic_line;
use crate::flags::Flag;
use crate::flags::FlagSetPool;
use crate::flags::decode_flags_or_alias;

fn ngram_3_ref(needle: &[char], haystack: &[char], any_mismatch: bool) -> i32 {
    let (l1, l2) = (needle.len(), haystack.len());
    let max_n = l1.min(l2).min(3);
    let mut score = 0i32;
    for n in 1..=max_n {
        let mut matches = 0i32;
        for sub in needle.windows(n) {
            if haystack.windows(n).any(|w| w == sub) {
                matches += 1;
            }
        }
        score += matches;
        if matches == 0 {
            break;
        }
    }
    let excess = if any_mismatch { l2.abs_diff(l1) as i32 - 2 } else { l2 as i32 - l1 as i32 - 2 };
    if excess > 0 {
        score -= excess;
    }
    score
}

fn lcs_ref(a: &[char], b: &[char]) -> usize {
    let mut prev = alloc::vec![0u16; b.len() + 1];
    let mut curr = alloc::vec![0u16; b.len() + 1];
    for &ca in a {
        curr[0] = 0;
        for (j, &cb) in b.iter().enumerate() {
            curr[j + 1] = if ca == cb { prev[j] + 1 } else { prev[j + 1].max(curr[j]) };
        }
        core::mem::swap(&mut prev, &mut curr);
    }
    usize::from(prev[b.len()])
}

fn slice_mask(chars: &[char]) -> u64 {
    chars.iter().fold(0u64, |m, &c| m | char_bit(c))
}

fn next_u64(state: &mut u64) -> u64 {
    let mut x = *state;
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    *state = x;
    x
}

fn starts_morph_tag_ref(s: &str) -> bool {
    let bytes = s.trim_ascii_start().as_bytes();
    bytes.len() >= 3
        && bytes[0].is_ascii_lowercase()
        && bytes[1].is_ascii_lowercase()
        && bytes[2] == b':'
}

fn parse_dic_line_ref(line: &str, mode: FlagMode, aliases: &[u16], ignore: &[char], line_no: usize)
    -> Result<(String, Vec<Flag>, Option<u16>), crate::HunspellError> {
    let mut stem = String::new();
    let mut flags = Vec::new();
    let head = line.split_once('\t').map_or(line, |(h, _)| h);
    let mut escaped = false;
    let mut slash_pos = None;
    for (idx, ch) in head.char_indices() {
        if escaped {
            if ch != '/' && ch != '\\' { stem.push('\\'); }
            stem.push(ch);
            escaped = false;
            continue;
        }
        if ch == '\\' { escaped = true; continue; }
        if ch == '/' { slash_pos = Some(idx); break; }
        if ch == ' ' && starts_morph_tag_ref(&head[idx + 1..]) { break; }
        stem.push(ch);
    }
    if escaped { stem.push('\\'); }
    while stem.ends_with(' ') { stem.pop(); }
    if !ignore.is_empty() { stem.retain(|ch| !ignore.contains(&ch)); }
    if stem.is_empty() {
        return Ok((stem, flags, None));
    }
    let alias = match slash_pos {
        Some(pos) => {
            let after = &head[pos + 1..];
            let tok = after.split_once(' ').map_or(after, |(f, _)| f);
            decode_flags_or_alias(mode, aliases, tok, line_no, &mut flags)?
        }
        None => None,
    };
    Ok((stem, flags, alias))
}

fn select_roots_ref<'a>(dict: &'a Dictionary, conv: &str) -> Vec<(i32, &'a str, &'a [Flag])> {
    let mut input_lc = Vec::new();
    let input_mask = fold_lowercase(conv, &mut input_lc);
    let min_shared = if input_lc.len() >= 3 { 2u32 } else { 1u32 };
    let mut roots: Vec<(i32, &'a str, &'a [Flag])> = Vec::new();
    let mut stem_lc = Vec::new();
    dict.words.for_each_entry(|stem, flags| {
        if stem.is_empty()
            || stem.len() > MAX_SUGGEST_CHARS * 4
            || dict.aff.is_forbidden(flags)
            || dict.aff.is_nosuggest(flags)
            || dict.aff.is_onlyincompound(flags)
        {
            return false;
        }
        let stem_mask = fold_lowercase(stem, &mut stem_lc);
        if stem_lc.is_empty()
            || stem_lc.len() > MAX_SUGGEST_CHARS
            || (input_mask & stem_mask).count_ones() < min_shared
        {
            return false;
        }
        let score = ngram_3_ref(&input_lc, &stem_lc, false);
        if score > 0 {
            insert_top(&mut roots, MAX_NGRAM_ROOTS, (score, stem, flags), |a, b| a.0 > b.0);
        }
        false
    });
    roots
}

fn run_select_roots<'a>(dict: &'a Dictionary, conv: &str) -> Vec<(i32, &'a str, &'a [Flag])> {
    let mut input_lc = Vec::new();
    let input_mask = fold_lowercase(conv, &mut input_lc);
    let input_ascii_vec: Option<Vec<u8>> =
        conv.is_ascii().then(|| conv.bytes().map(|b| b.to_ascii_lowercase()).collect());
    let pre = NeedleNgrams::new(&input_lc);
    dict.select_ngram_roots(&input_lc, input_ascii_vec.as_deref(), input_mask, pre.as_ref())
        .into_iter()
        .map(|r| (r.score, r.stem, r.flags))
        .collect()
}

#[test]
fn first_byte_index_matches_unindexed_partition_point_and_handles_empty() {
    let dic = "10\nzebra/Z\napple/A\napple/B\napricot\n\u{00df}eta\n\u{00e9}clair\n\u{0130}stanbul\n\u{043f}\u{0440}\u{0438}\u{0432}\u{0435}\u{0442}\n";
    let mut wl = WordList::parse(dic, FlagMode::Short, &[], &[], FlagSetPool::new(), BTreeMap::new())
        .expect("parse dic");
    wl.add_line("added/C", FlagMode::Short, &[], &[]).expect("add");
    wl.add_line("apple/D", FlagMode::Short, &[], &[]).expect("add homonym");

    assert!(wl.base_bucket("").is_empty());
    assert!(wl.base_bucket("q").is_empty());
    assert_eq!(wl.base_bucket("added").len(), 3);
    assert!(wl.base_bucket("missing").is_empty());
    assert_eq!(wl.base_bucket("a").len(), 3);
    assert_eq!(wl.base_bucket("\u{00df}").len(), 2);
    assert_eq!(wl.base_bucket("\u{0130}").len(), 1);

    // `for_each_entry` already yields `added_entries` then `entries` in `(stem, flag_idx)` order.
    let mut base_sorted: Vec<(String, Vec<Flag>)> = Vec::new();
    let mut added_sorted: Vec<(String, Vec<Flag>)> = Vec::new();
    wl.for_each_entry(|stem, flags| {
        if stem == "added" || flags == [Flag::from(b'D')] {
            added_sorted.push((String::from(stem), flags.to_vec()));
        } else {
            base_sorted.push((String::from(stem), flags.to_vec()));
        }
        false
    });

    let probes = [
        "", "a", "apple", "apricot", "app", "added", "zebra", "missing", "\u{00df}eta",
        "\u{00e9}clair", "\u{0130}stanbul", "\u{043f}\u{0440}\u{0438}\u{0432}\u{0435}\u{0442}",
        "\u{007f}", "\u{1f980}",
    ];
    for probe in probes {
        let mut got: Vec<Vec<Flag>> = Vec::new();
        wl.for_each_flags(probe, |f| {
            got.push(f.to_vec());
            false
        });
        let mut expected: Vec<Vec<Flag>> = Vec::new();
        for table in [&base_sorted, &added_sorted] {
            let start = table.partition_point(|(s, _)| s.as_str() < probe);
            for (s, f) in &table[start..] {
                if s != probe {
                    break;
                }
                expected.push(f.clone());
            }
        }
        assert_eq!(got, expected, "probe={probe:?}");
    }

    let empty = WordList::parse("0\n", FlagMode::Short, &[], &[], FlagSetPool::new(), BTreeMap::new())
        .expect("parse empty");
    assert!(empty.base_bucket("").is_empty());
    assert!(empty.base_bucket("x").is_empty());
    let mut seen = false;
    empty.for_each_flags("", |_| {
        seen = true;
        true
    });
    assert!(!seen);
}

#[test]
fn parse_dic_line_fast_path_matches_reference_across_escapes_and_morph_tags() {
    let cases = [
        "", " ", "   ", "/", " /S", "plain", "plain/AB", "plain   ", "plain   /AB",
        "plain/AB po:noun", "plain po:noun", "plain  st:root", "plain po:noun/AB",
        "plain po:noun \\x", "multi word", "multi word/S", "multi word po:verb",
        "caf\u{00e9}/S", "a\\/b/S", "a\\\\b/S", "a\\b/S", "a\\", "a\\ po:noun",
        "foo\\bar/S\tpo:noun", "foo/S\tst:bar", "foo\tpo:noun", "a/\\S", "123/4",
        "x y:notmorph/S", "x AB:notmorph/S", "x a:/S", "x ab:/S", "  lead  ",
        "re'entry/S", "foo   po:noun", "foo/S   trailing", "foo\\",
    ];
    let mut stem_buf = String::new();
    let mut flag_buf = Vec::new();
    let aliases = [1u16, 2u16];
    let ignores: [&[char]; 2] = [&[], &['\'', 'e']];
    let modes = [FlagMode::Short, FlagMode::Utf8];
    for &line in &cases {
        for &ignore in &ignores {
            for &mode in &modes {
                for use_alias in [false, true] {
                    let al: &[u16] = if use_alias { &aliases } else { &[] };
                    let got = parse_dic_line(line, mode, al, ignore, 7, &mut stem_buf, &mut flag_buf)
                        .map(|a| (stem_buf.clone(), flag_buf.clone(), a));
                    let expected = parse_dic_line_ref(line, mode, al, ignore, 7);
                    assert_eq!(got, expected, "line={line:?} mode={mode:?} alias={use_alias}");
                }
            }
        }
    }
}

#[test]
fn flag_set_handles_inline_and_overflow_boundaries() {
    let mut set = FlagSet::new();
    assert!(set.is_empty());
    let targets: [Flag; 12] = [0, 1, 63, 64, 127, 128, 255, 256, 257, 1024, 65_535, 0x10_FFFF];
    for &f in targets.iter().rev() {
        set.insert(f);
        set.insert(f);
    }
    assert!(!set.is_empty());
    for probe in [0, 1, 2, 62, 63, 64, 65, 127, 128, 254, 255, 256, 257, 512, 1024, 65_534, 65_535, 65_536, 0x10_FFFF] {
        assert_eq!(set.contains(probe), targets.contains(&probe), "flag={probe}");
    }
    let cloned = set.clone();
    for &f in &targets {
        assert!(cloned.contains(f));
    }
    let mut high_only = FlagSet::new();
    high_only.insert(256);
    assert!(!high_only.is_empty());
    assert!(high_only.contains(256));
    assert!(!high_only.contains(0));
}

#[test]
fn ngram_bounds_ascii_path_and_lcs_match_reference() {
    let long_a: String = core::iter::repeat_n("AbCdEf", 14).collect();
    let long_b: String = core::iter::repeat_n("aBcDeX", 15).collect();
    let ascii_words = [
        "", "a", "A", "ab", "aa", "abc", "TOMMOROW", "tomorrow", "dissapoint", "disappoint",
        "a!b", "a!!", "axbxcxd", "abcd", "zzzzzz", "\0@\x7f", long_a.as_str(), long_b.as_str(),
    ];
    for &n_raw in &ascii_words {
        let n_bytes: Vec<u8> = n_raw.bytes().map(|b| b.to_ascii_lowercase()).collect();
        let n_chars: Vec<char> = n_bytes.iter().map(|&b| char::from(b)).collect();
        let pre = NeedleNgrams::new(&n_chars);
        for &h_raw in &ascii_words {
            let h_bytes = h_raw.as_bytes();
            let h_chars: Vec<char> = h_bytes.iter().map(|&b| char::from(b.to_ascii_lowercase())).collect();
            let h_bits = ascii_lower_bits(h_bytes);
            assert_eq!(ascii_bits_to_mask64(h_bits), slice_mask(&h_chars));
            let mut prev = alloc::vec![0u16; n_bytes.len() + 1];
            let mut curr = alloc::vec![0u16; n_bytes.len() + 1];
            let h_lower: Vec<u8> = h_bytes.iter().map(|&b| b.to_ascii_lowercase()).collect();
            assert_eq!(lcs_len(&h_lower, &n_bytes, &mut prev, &mut curr), lcs_ref(&h_chars, &n_chars));
            for any_mm in [false, true] {
                let exact = ngram_3_ref(&n_chars, &h_chars, any_mm);
                assert!(ngram_len_upper_bound(n_chars.len(), h_chars.len(), any_mm) >= exact);
                assert_eq!(ngram_3(&n_chars, pre.as_ref(), &h_chars, slice_mask(&h_chars), any_mm), exact);
                for floor in [None, Some(exact - 2), Some(exact - 1), Some(exact), Some(exact + 1)] {
                    let want = floor.map_or(Some(exact), |f| (exact > f).then_some(exact));
                    let mut out_buf = [0xFFu8; MAX_SUGGEST_CHARS];
                    let got = ngram_3_ascii_above(&n_bytes, pre.as_ref(), h_bytes, h_bits, any_mm, floor, Some(&mut out_buf));
                    assert_eq!(got, want);
                    if got.is_some() && h_bytes.len() <= MAX_SUGGEST_CHARS {
                        assert_eq!(&out_buf[..h_bytes.len()], h_lower.as_slice());
                    }
                    assert_eq!(ngram_3_chars_bounded(&n_chars, pre.as_ref(), &h_chars, slice_mask(&h_chars), any_mm, floor), want);
                    let mut widen = Vec::new();
                    let got_m = ngram_3_chars_ascii_hay(&n_chars, pre.as_ref(), h_bytes, h_bits, any_mm, floor, &mut widen, true);
                    assert_eq!(got_m, want);
                    if got_m.is_some() {
                        assert_eq!(widen, h_chars);
                    }
                }
            }
        }
    }

    let alphabet = ['a', 'b', 'c', 'd', 'e', 'x', '!', '\0', '\u{00df}', '\u{00e9}', '\u{0436}', '\u{4e2d}'];
    let mut seed = 0xCAFE_BABE_DEAD_BEEFu64;
    let (mut n_c, mut h_c) = (Vec::new(), Vec::new());
    for i in 0..1_500usize {
        n_c.clear();
        h_c.clear();
        let l1 = (next_u64(&mut seed) as usize) % 24;
        let l2 = (next_u64(&mut seed) as usize) % 24;
        for _ in 0..l1 { n_c.push(alphabet[(next_u64(&mut seed) as usize) % alphabet.len()]); }
        for _ in 0..l2 { h_c.push(alphabet[(next_u64(&mut seed) as usize) % alphabet.len()]); }
        let any_mm = (i & 1) == 1;
        let exact = ngram_3_ref(&n_c, &h_c, any_mm);
        let max_n = l1.min(l2).min(3);
        let pen = ngram_penalty(l1, l2, any_mm);
        assert!(ngram_len_upper_bound(l1, l2, any_mm) >= exact);
        let m1 = n_c.iter().filter(|c| h_c.contains(c)).count() as i32;
        assert!(ngram_unigram_upper_bound(m1, (m1 - 1).max(0), (m1 - 2).max(0), max_n, pen) >= exact);
        let pre = NeedleNgrams::new(&n_c);
        let hm = slice_mask(&h_c);
        assert_eq!(ngram_3_chars_bounded(&n_c, pre.as_ref(), &h_c, hm, any_mm, Some(exact)), None);
        assert_eq!(ngram_3_chars_bounded(&n_c, pre.as_ref(), &h_c, hm, any_mm, Some(exact - 1)), Some(exact));
    }
}

#[test]
fn select_roots_ties_and_phase2b_affixes_match_reference() {
    let mut dic = String::from("120\n");
    for i in 0..90u32 {
        dic.push_str(&format!("t{i:02}mmorow\n"));
    }
    dic.push_str("a\n\u{00df}\nstra\u{00df}e\ncaf\u{00e9}\n\u{0130}stanbul\n\u{043f}\u{0440}\u{0438}\u{0432}\u{0435}\u{0442}\n");
    let over: String = core::iter::repeat_n('t', MAX_SUGGEST_CHARS + 3).collect();
    dic.push_str(&over);
    dic.push_str("\nforbidden_word/F\n");
    let mut dict = Dictionary::new("SET UTF-8\nFORBIDDENWORD F\n", &dic).expect("parse");
    dict.add("forbidden_word").expect("override");
    dict.add("t00mmorow").expect("added tie");

    for q in ["tommorow", "a", "caf\u{00e9}", "strasse", "\u{0130}stanbul", "\u{043f}\u{0440}\u{0438}\u{0435}\u{0435}\u{0442}", "a!b", "a!!"] {
        assert_eq!(run_select_roots(&dict, q), select_roots_ref(&dict, q), "q={q:?}");
    }

    // Verify NgramScorer top-64 pruning retains identical top scores when saturated.
    let needle_chars: Vec<char> = "tommorow".chars().collect();
    let needle_bytes = b"tommorow";
    let pre = NeedleNgrams::new(&needle_chars);
    let mut scorer = NgramScorer::new(&needle_chars, Some(needle_bytes), pre.as_ref());
    for i in 0..100u32 {
        scorer.consider(&format!("t{i:02}mmorow"));
    }
    scorer.consider("tomorrow");
    assert_eq!((scorer.scored.len(), scorer.scored[0].word.as_str(), scorer.scored[1].word.as_str()), (64, "tomorrow", "t00mmorow"));

    // Verify CIRCUMFIX + NEEDAFFIX + continuation flags with FLAG num spanning < 256 and >= 256.
    let aff = concat!(
        "SET UTF-8\nFLAG num\nCIRCUMFIX 65535\nNEEDAFFIX 255\n",
        "PFX 0 Y 1\nPFX 0 0 ge/65535 .\nSFX 256 Y 1\nSFX 256 0 t/65535 .\n",
        "PFX 10 Y 1\nPFX 10 0 un/300 .\nSFX 300 Y 1\nSFX 300 0 able .\n",
    );
    let adic = "2\nmach/0,255,256\nread/10\n";
    let adict = Dictionary::new(aff, adic).expect("parse num aff");
    assert!(!adict.check("mach") && !adict.check("gemach") && !adict.check("macht"));
    assert!(adict.check("gemacht") && adict.check("unreadable"));
    let mut out = Vec::new();
    adict.suggest("gmaxht", &mut out);
    assert_eq!(out, ["gemacht"]);
    adict.suggest("unradxble", &mut out);
    assert_eq!(out, ["unreadable"]);
}
