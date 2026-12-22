use alloc::vec;
use alloc::vec::Vec;
use core::cmp::Ordering;

use super::{
    DEFAULT_GLYPH_NAME_COUNT, GLYPH_BLOCK_OFFS, GLYPH_HEADERS, GLYPH_IDS, GLYPH_SUFFIXES,
    POST_V1, POST_V2, Post, decode_glyph_span, glyph_block_head, lookup_default_glyph_id,
};

/// Verbatim 258-entry standard Macintosh PostScript glyph-name oracle (GID `0..258`).
#[rustfmt::skip]
pub(super) const DEFAULT_GLYPH_NAMES: [&str; DEFAULT_GLYPH_NAME_COUNT] = [
    ".notdef", ".null", "nonmarkingreturn", "space", "exclam", "quotedbl", "numbersign", "dollar",
    "percent", "ampersand", "quotesingle", "parenleft", "parenright", "asterisk", "plus", "comma",
    "hyphen", "period", "slash", "zero", "one", "two", "three", "four", "five", "six", "seven",
    "eight", "nine", "colon", "semicolon", "less", "equal", "greater", "question", "at", "A", "B",
    "C", "D", "E", "F", "G", "H", "I", "J", "K", "L", "M", "N", "O", "P", "Q", "R", "S", "T", "U",
    "V", "W", "X", "Y", "Z", "bracketleft", "backslash", "bracketright", "asciicircum",
    "underscore", "grave", "a", "b", "c", "d", "e", "f", "g", "h", "i", "j", "k", "l", "m", "n",
    "o", "p", "q", "r", "s", "t", "u", "v", "w", "x", "y", "z", "braceleft", "bar", "braceright",
    "asciitilde", "Adieresis", "Aring", "Ccedilla", "Eacute", "Ntilde", "Odieresis", "Udieresis",
    "aacute", "agrave", "acircumflex", "adieresis", "atilde", "aring", "ccedilla", "eacute",
    "egrave", "ecircumflex", "edieresis", "iacute", "igrave", "icircumflex", "idieresis", "ntilde",
    "oacute", "ograve", "ocircumflex", "odieresis", "otilde", "uacute", "ugrave", "ucircumflex",
    "udieresis", "dagger", "degree", "cent", "sterling", "section", "bullet", "paragraph",
    "germandbls", "registered", "copyright", "trademark", "acute", "dieresis", "notequal", "AE",
    "Oslash", "infinity", "plusminus", "lessequal", "greaterequal", "yen", "mu", "partialdiff",
    "summation", "product", "pi", "integral", "ordfeminine", "ordmasculine", "Omega", "ae",
    "oslash", "questiondown", "exclamdown", "logicalnot", "radical", "florin", "approxequal",
    "Delta", "guillemotleft", "guillemotright", "ellipsis", "nonbreakingspace", "Agrave", "Atilde",
    "Otilde", "OE", "oe", "endash", "emdash", "quotedblleft", "quotedblright", "quoteleft",
    "quoteright", "divide", "lozenge", "ydieresis", "Ydieresis", "fraction", "currency",
    "guilsinglleft", "guilsinglright", "fi", "fl", "daggerdbl", "periodcentered", "quotesinglbase",
    "quotedblbase", "perthousand", "Acircumflex", "Ecircumflex", "Aacute", "Edieresis", "Egrave",
    "Iacute", "Icircumflex", "Idieresis", "Igrave", "Oacute", "Ocircumflex", "apple", "Ograve",
    "Uacute", "Ucircumflex", "Ugrave", "dotlessi", "circumflex", "tilde", "macron", "breve",
    "dotaccent", "ring", "cedilla", "hungarumlaut", "ogonek", "caron", "Lslash", "lslash",
    "Scaron", "scaron", "Zcaron", "zcaron", "brokenbar", "Eth", "eth", "Yacute", "yacute", "Thorn",
    "thorn", "minus", "multiply", "onesuperior", "twosuperior", "threesuperior", "onehalf",
    "onequarter", "threequarters", "franc", "Gbreve", "gbreve", "Idotaccent", "Scedilla",
    "scedilla", "Cacute", "cacute", "Ccaron", "ccaron", "dcroat",
];

fn oracle_lookup(needle: &[u8]) -> Option<u16> {
    DEFAULT_GLYPH_NAMES
        .iter()
        .position(|&name| name.as_bytes() == needle)
        .map(|idx| idx as u16)
}

fn make_post(version: u32) -> [u8; 32] {
    let mut data = [0u8; 32];
    data[..4].copy_from_slice(&version.to_be_bytes());
    data
}

fn make_post_v2(indices: &[u16], extra_names: &[&str]) -> Vec<u8> {
    let mut data = vec![0u8; 32];
    data[..4].copy_from_slice(&POST_V2.to_be_bytes());
    data.extend_from_slice(&(indices.len() as u16).to_be_bytes());
    for &idx in indices {
        data.extend_from_slice(&idx.to_be_bytes());
    }
    for &name in extra_names {
        data.push(name.len() as u8);
        data.extend_from_slice(name.as_bytes());
    }
    data
}

#[test]
fn front_coded_stream_bijection_and_block_boundaries() {
    assert_eq!(GLYPH_BLOCK_OFFS.len(), 16);
    assert_eq!(GLYPH_BLOCK_OFFS[0], 0);
    assert_eq!(GLYPH_HEADERS.len(), 256);
    assert_eq!(GLYPH_SUFFIXES.len(), 1225);
    assert_eq!(GLYPH_IDS.len(), 256);

    let mut seen = [false; 256];
    let mut pos = 0usize;
    let mut buf = [0u8; 16];
    let mut prev = [0u8; 16];
    let mut prev_len = 0usize;

    for block in 0usize..16usize {
        assert_eq!(pos, usize::from(GLYPH_BLOCK_OFFS[block]), "block {block} offset");
        let base = block * 16;
        let head = glyph_block_head(block);
        let head_gid = usize::from(GLYPH_IDS[base]);
        assert_eq!(head, DEFAULT_GLYPH_NAMES[head_gid].as_bytes(), "block {block} head");

        for off in 0usize..16usize {
            let idx = base + off;
            let (shared, slen, start) = decode_glyph_span(GLYPH_HEADERS[idx], &GLYPH_SUFFIXES, pos);
            if off == 0 {
                assert_eq!(shared, 0, "block {block} head must reset shared prefix");
            }
            assert!(shared <= 15 && slen >= 1 && shared + slen <= 16);
            let len = shared + slen;
            let end = start + slen;
            buf[shared..len].copy_from_slice(&GLYPH_SUFFIXES[start..end]);
            pos = end;

            let cur = &buf[..len];
            assert!(cur.is_ascii());
            if idx > 0 {
                assert_eq!(prev[..prev_len].cmp(cur), Ordering::Less, "entry {idx} order");
            }
            prev[..len].copy_from_slice(cur);
            prev_len = len;

            let gid = GLYPH_IDS[idx];
            assert!(!seen[usize::from(gid)], "duplicate gid {gid}");
            seen[usize::from(gid)] = true;
            assert_eq!(cur, DEFAULT_GLYPH_NAMES[usize::from(gid)].as_bytes(), "entry {idx}");
        }
    }
    assert_eq!(pos, GLYPH_SUFFIXES.len(), "trailing suffix bytes");
    assert!(seen.iter().all(|&present| present));

    for idx in [0usize, 15, 16, 17, 240, 255] {
        let gid = GLYPH_IDS[idx];
        let name = DEFAULT_GLYPH_NAMES[usize::from(gid)];
        assert_eq!(lookup_default_glyph_id(name.as_bytes()), Some(u16::from(gid)), "idx {idx}");
    }
}

#[test]
fn round_trip_all_258_names_and_escape_span() {
    for (gid, &name) in DEFAULT_GLYPH_NAMES.iter().enumerate() {
        assert_eq!(lookup_default_glyph_id(name.as_bytes()), Some(gid as u16), "{name}");
    }
    assert_eq!(lookup_default_glyph_id(b"ccaron"), Some(256));
    assert_eq!(lookup_default_glyph_id(b"dcroat"), Some(257));
    assert_eq!(lookup_default_glyph_id(b"nonmarkingreturn"), Some(2));
    assert_eq!(lookup_default_glyph_id(b"nonbreakingspace"), Some(172));
    assert_eq!(decode_glyph_span(0x0F, &[16, b'a'], 0), (0, 16, 1));
    assert_eq!(decode_glyph_span(0x1F, &[15, b'b'], 0), (1, 15, 1));
    assert_eq!(decode_glyph_span(0x1E, &[], 0), (1, 15, 0));
}

#[test]
fn neighbor_prefix_suffix_and_invalid_probes() {
    for miss in [
        &b""[..],
        b"\0",
        b"!",
        b"-",
        b"nonbreakingspace0",
        b"aaaaaaaaaaaaaaaaa",
        b"Dcroat",
        b"zcaron0",
        b"{",
        b"~",
        b"\x80",
        b"caf\xc3\xa9",
        b".notdef\xff",
        b"A\0",
    ] {
        assert_eq!(lookup_default_glyph_id(miss), None, "unexpected hit for {miss:?}");
    }
    let oversized = [b'a'; 256];
    assert_eq!(lookup_default_glyph_id(&oversized), None);

    let mut probe = Vec::with_capacity(20);
    for name in DEFAULT_GLYPH_NAMES {
        let bytes = name.as_bytes();
        let len = bytes.len();
        if len > 1 {
            let prefix = &bytes[..len - 1];
            assert_eq!(lookup_default_glyph_id(prefix), oracle_lookup(prefix));
            let tail = &bytes[1..];
            assert_eq!(lookup_default_glyph_id(tail), oracle_lookup(tail));
        }
        for extra in [b'.', b'0', b'a', b'z'] {
            probe.clear();
            probe.extend_from_slice(bytes);
            probe.push(extra);
            assert_eq!(lookup_default_glyph_id(&probe), oracle_lookup(&probe));
            probe.clear();
            probe.push(extra);
            probe.extend_from_slice(bytes);
            assert_eq!(lookup_default_glyph_id(&probe), oracle_lookup(&probe));
        }
        for pos in 0usize..len {
            let orig = bytes[pos];
            for delta in [-1i16, 1i16] {
                let next = i16::from(orig) + delta;
                if next >= 0 && next <= 0x7F {
                    probe.clear();
                    probe.extend_from_slice(bytes);
                    probe[pos] = next as u8;
                    assert_eq!(lookup_default_glyph_id(&probe), oracle_lookup(&probe));
                }
            }
        }
    }
}

#[test]
fn post_v1_v2_and_v3_lookup_semantics() {
    let v1_raw = make_post(POST_V1);
    let v1 = Post::parse(&v1_raw).unwrap();
    for (gid, &name) in DEFAULT_GLYPH_NAMES.iter().enumerate() {
        assert_eq!(v1.glyph_id_by_name(name), Some(gid as u16), "v1 {name}");
    }
    assert_eq!(v1.glyph_id_by_name(""), None);
    assert_eq!(v1.glyph_id_by_name("nonbreakingspace0"), None);
    assert_eq!(v1.glyph_id_by_name("é"), None);

    let v2_raw = make_post_v2(
        &[256, 257, 172, 2, 258, 259],
        &["very_long_extra_glyph_name_2026", ""],
    );
    let v2 = Post::parse(&v2_raw).unwrap();
    assert_eq!(v2.glyph_id_by_name("ccaron"), Some(0));
    assert_eq!(v2.glyph_id_by_name("dcroat"), Some(1));
    assert_eq!(v2.glyph_id_by_name("nonbreakingspace"), Some(2));
    assert_eq!(v2.glyph_id_by_name("nonmarkingreturn"), Some(3));
    assert_eq!(v2.glyph_id_by_name("very_long_extra_glyph_name_2026"), Some(4));
    assert_eq!(v2.glyph_id_by_name(""), Some(5));
    assert_eq!(v2.glyph_id_by_name("missing"), None);
    assert_eq!(v2.glyph_id_by_name("é"), None);

    let shadow_extra = make_post_v2(&[258, 256, 259, 257], &["ccaron", "dcroat"]);
    let shadow_extra_post = Post::parse(&shadow_extra).unwrap();
    assert_eq!(shadow_extra_post.glyph_id_by_name("ccaron"), Some(0));
    assert_eq!(shadow_extra_post.glyph_id_by_name("dcroat"), Some(2));

    let shadow_std = make_post_v2(&[256, 258, 257, 259], &["ccaron", "dcroat"]);
    let shadow_std_post = Post::parse(&shadow_std).unwrap();
    assert_eq!(shadow_std_post.glyph_id_by_name("ccaron"), Some(0));
    assert_eq!(shadow_std_post.glyph_id_by_name("dcroat"), Some(2));

    let v3_raw = make_post(0x0003_0000);
    let v3 = Post::parse(&v3_raw).unwrap();
    assert_eq!(v3.glyph_id_by_name(".notdef"), None);
    assert_eq!(v3.glyph_id_by_name("ccaron"), None);
    assert_eq!(v3.glyph_id_by_name("dcroat"), None);
}
