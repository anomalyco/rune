//! 16-key block front-coded runtime key table with `O(1)`-stack lookup.
//!
//! Each block starts at a byte offset stored in `checkpoints` and encodes up to `BLOCK_SIZE`
//! strictly byte-sorted UTF-8 keys as `(shared_prefix, suffix_len, suffix_bytes...)` using unsigned
//! LEB128 varints (1 byte for values `0..=127`, supporting arbitrary lengths up to `u32::MAX`).
//! The first entry of every block has `shared_prefix == 0`, so binary search over block heads needs
//! no decoding buffer or heap allocation.

#![forbid(unsafe_code)]

#[cfg(feature = "runtime")]
use core::cmp::Ordering;
#[cfg(feature = "runtime")]
use std::sync::OnceLock;

/// Number of sorted keys stored per front-coded block.
const BLOCK_SIZE: usize = 16;

/// Front-coded, byte-sorted message key table emitted by `codegen` for [`crate::Catalog`].
///
/// Storing packed keys inside `CATALOG` leaves `pub const KEYS: &[&str]` compile-time-only unless
/// referenced at run time, eliminating per-key pointer/length entries and dynamic relocations.
#[cfg(feature = "runtime")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PackedKeys {
    checkpoints: &'static [u32],
    data: &'static [u8],
    len: u32,
}

#[cfg(feature = "runtime")]
impl PackedKeys {
    /// Creates a front-coded key table from block checkpoint byte offsets, encoded entry bytes,
    /// and total key count.
    pub const fn new(checkpoints: &'static [u32], data: &'static [u8], len: u32) -> Self {
        Self {
            checkpoints,
            data,
            len,
        }
    }

    /// Number of keys encoded in this table.
    pub const fn len(&self) -> usize {
        self.len as usize
    }

    /// Whether this table contains no keys.
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Returns the sorted index of `name`, or `None` if absent (or if the packed stream is invalid).
    ///
    /// Binary-searches block checkpoints and then scans at most 16 entries by tracking only the
    /// longest common prefix with the previous key (`O(1)` stack space, zero heap allocation,
    /// arbitrary key length).
    pub fn find(&self, name: &str) -> Option<usize> {
        let total = self.len();
        let block_count = total.div_ceil(BLOCK_SIZE).min(self.checkpoints.len());
        if block_count == 0 {
            return None;
        }
        let target = name.as_bytes();
        let mut lo = 0usize;
        let mut hi = block_count;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let mut pos = *self.checkpoints.get(mid)? as usize;
            let (shared, head) = decode_entry(self.data, &mut pos)?;
            if shared != 0 {
                return None;
            }
            match head.cmp(target) {
                Ordering::Less => lo = mid + 1,
                Ordering::Greater => hi = mid,
                Ordering::Equal => return Some(mid * BLOCK_SIZE),
            }
        }
        if lo == 0 {
            return None;
        }
        let block = lo - 1;
        let base = block * BLOCK_SIZE;
        let block_len = (total - base).min(BLOCK_SIZE);
        let mut pos = *self.checkpoints.get(block)? as usize;
        let (shared0, head) = decode_entry(self.data, &mut pos)?;
        if shared0 != 0 {
            return None;
        }
        let mut prev_len = head.len();
        let mut lcp = common_prefix_len(head, target);
        for offset in 1..block_len {
            let (shared, suffix) = decode_entry(self.data, &mut pos)?;
            if shared > prev_len {
                return None;
            }
            prev_len = shared.checked_add(suffix.len())?;
            if shared > lcp {
                continue;
            }
            let tail = target.get(shared..)?;
            let extra = common_prefix_len(suffix, tail);
            let next_lcp = shared.checked_add(extra)?;
            match suffix.get(extra).cmp(&tail.get(extra)) {
                Ordering::Equal => return Some(base + offset),
                Ordering::Less => lcp = next_lcp,
                Ordering::Greater => return None,
            }
        }
        None
    }

    /// Reconstructs each key in sorted order using a single reused byte buffer and invokes
    /// `f(index, key)`.
    pub fn for_each_key(&self, mut f: impl FnMut(usize, &str)) {
        let total = self.len();
        if total == 0 {
            return;
        }
        let mut buf: Vec<u8> = Vec::new();
        let mut idx = 0usize;
        for &offset in self.checkpoints {
            if idx >= total {
                break;
            }
            let mut pos = offset as usize;
            let block_end = total.min(idx.saturating_add(BLOCK_SIZE));
            let mut prev_len = 0usize;
            while idx < block_end {
                let Some((shared, suffix)) = decode_entry(self.data, &mut pos) else {
                    return;
                };
                if (idx % BLOCK_SIZE == 0 && shared != 0) || shared > prev_len {
                    return;
                }
                buf.truncate(shared);
                buf.extend_from_slice(suffix);
                prev_len = buf.len();
                let Ok(key) = core::str::from_utf8(&buf) else {
                    return;
                };
                f(idx, key);
                idx += 1;
            }
        }
    }

    /// Upper bound on decodable keys (every encoded entry occupies at least two varint bytes).
    fn max_entries(&self) -> usize {
        self.len().min(self.data.len() / 2)
    }

    /// Lazily unpacks every key into one leaked backing string and one leaked slice table.
    #[cold]
    #[inline(never)]
    fn materialize(&self) -> &'static [&'static str] {
        let cap = self.max_entries();
        if cap == 0 {
            return &[];
        }
        let mut total_bytes = 0usize;
        self.for_each_key(|_, key| {
            total_bytes = total_bytes.saturating_add(key.len());
        });
        let mut buf = String::with_capacity(total_bytes);
        let mut ends: Vec<usize> = Vec::with_capacity(cap);
        self.for_each_key(|_, key| {
            buf.push_str(key);
            ends.push(buf.len());
        });
        if ends.is_empty() {
            return &[];
        }
        let text: &'static str = Box::leak(buf.into_boxed_str());
        let mut slices: Vec<&'static str> = Vec::with_capacity(ends.len());
        let mut start = 0usize;
        for end in ends {
            slices.push(&text[start..end]);
            start = end;
        }
        Box::leak(slices.into_boxed_slice())
    }
}

/// Runtime key storage shared between slice-backed and front-coded catalogs.
#[cfg(feature = "runtime")]
#[derive(Clone, Copy, Debug)]
pub(crate) enum KeyTable {
    Slice(&'static [&'static str]),
    Packed(PackedKeys),
}

#[cfg(feature = "runtime")]
impl KeyTable {
    pub(crate) const fn len(&self) -> usize {
        match *self {
            Self::Slice(keys) => keys.len(),
            Self::Packed(packed) => packed.len(),
        }
    }

    pub(crate) fn find(&self, name: &str) -> Option<usize> {
        match *self {
            Self::Slice(keys) => crate::catalog::find(keys, name),
            Self::Packed(packed) => packed.find(name),
        }
    }

    pub(crate) fn as_slice(
        &self,
        cache: &OnceLock<&'static [&'static str]>,
    ) -> &'static [&'static str] {
        match *self {
            Self::Slice(keys) => keys,
            Self::Packed(packed) => cache.get_or_init(|| packed.materialize()),
        }
    }

    pub(crate) fn blob<'m>(&self, message: impl Fn(&str) -> Option<&'m str>) -> (String, Vec<u8>) {
        match *self {
            Self::Slice(keys) => crate::catalog::blob(keys, message, |_| None),
            Self::Packed(packed) => {
                let mut text = String::new();
                let mut spans: Vec<u8> = Vec::with_capacity(packed.max_entries().saturating_mul(8));
                packed.for_each_key(|_, key| {
                    let (start, len) = if let Some(msg) = message(key) {
                        let start = text.len() as u32;
                        text.push_str(msg);
                        (start, msg.len() as u32)
                    } else {
                        (u32::MAX, 0)
                    };
                    spans.extend_from_slice(&start.to_le_bytes());
                    spans.extend_from_slice(&len.to_le_bytes());
                });
                (text, spans)
            }
        }
    }
}

fn common_prefix_len(a: &[u8], b: &[u8]) -> usize {
    a.iter().zip(b).take_while(|(x, y)| x == y).count()
}

#[cfg(feature = "runtime")]
fn decode_varint(data: &[u8], pos: &mut usize) -> Option<usize> {
    let mut value = 0u32;
    let mut shift = 0u32;
    loop {
        let byte = *data.get(*pos)?;
        *pos += 1;
        if shift == 28 && byte > 0x0f {
            return None;
        }
        value |= u32::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            return usize::try_from(value).ok();
        }
        shift += 7;
    }
}

#[cfg(feature = "runtime")]
fn decode_entry<'a>(data: &'a [u8], pos: &mut usize) -> Option<(usize, &'a [u8])> {
    let shared = decode_varint(data, pos)?;
    let suffix_len = decode_varint(data, pos)?;
    let end = pos.checked_add(suffix_len)?;
    let suffix = data.get(*pos..end)?;
    *pos = end;
    Some((shared, suffix))
}

#[cfg(any(feature = "codegen", all(test, feature = "runtime")))]
fn encode_varint(out: &mut Vec<u8>, mut value: u32) {
    loop {
        let byte = (value & 0x7f) as u8;
        value >>= 7;
        if value == 0 {
            out.push(byte);
            return;
        }
        out.push(byte | 0x80);
    }
}

/// Encodes strictly byte-sorted `keys` into `(checkpoints, data)` blocks of 16 keys.
///
/// Returns `None` if `keys.len()` or any byte offset or length exceeds `u32::MAX`.
#[cfg(any(feature = "codegen", all(test, feature = "runtime")))]
pub(crate) fn encode(keys: &[&str]) -> Option<(Vec<u32>, Vec<u8>)> {
    if u32::try_from(keys.len()).is_err() {
        return None;
    }
    let mut checkpoints: Vec<u32> = Vec::with_capacity(keys.len().div_ceil(BLOCK_SIZE));
    let mut data: Vec<u8> = Vec::with_capacity(keys.len().saturating_mul(12));
    let mut prev: &[u8] = &[];
    for (idx, key) in keys.iter().enumerate() {
        let bytes = key.as_bytes();
        if idx > 0 {
            debug_assert!(prev < bytes, "packed keys must be strictly byte-sorted");
        }
        let shared = if idx % BLOCK_SIZE == 0 {
            checkpoints.push(u32::try_from(data.len()).ok()?);
            0
        } else {
            common_prefix_len(prev, bytes)
        };
        let suffix = &bytes[shared..];
        encode_varint(&mut data, u32::try_from(shared).ok()?);
        encode_varint(&mut data, u32::try_from(suffix.len()).ok()?);
        data.extend_from_slice(suffix);
        prev = bytes;
    }
    u32::try_from(data.len()).ok()?;
    Some((checkpoints, data))
}

#[cfg(test)]
#[cfg(feature = "runtime")]
mod tests {
    use super::{BLOCK_SIZE, PackedKeys, decode_varint, encode, encode_varint};
    use crate::I18n;
    use crate::catalog::{Catalog, Key, LocaleInfo, Messages};

    const fn span(start: u32, len: u32) -> [u8; 8] {
        let s = start.to_le_bytes();
        let l = len.to_le_bytes();
        [s[0], s[1], s[2], s[3], l[0], l[1], l[2], l[3]]
    }

    fn pack_static(keys: &[&str]) -> PackedKeys {
        let (checkpoints, data) = encode(keys).expect("encode packed keys");
        let len = u32::try_from(keys.len()).expect("key count fits in u32");
        let checkpoints: &'static [u32] = Box::leak(checkpoints.into_boxed_slice());
        let data: &'static [u8] = Box::leak(data.into_boxed_slice());
        PackedKeys::new(checkpoints, data, len)
    }

    fn verify_all(keys: &[&str]) {
        let packed = pack_static(keys);
        assert_eq!(packed.len(), keys.len());
        assert_eq!(packed.is_empty(), keys.is_empty());

        let mut decoded: Vec<(usize, String)> = Vec::new();
        packed.for_each_key(|idx, key| decoded.push((idx, key.to_owned())));
        assert_eq!(decoded.len(), keys.len());
        for (idx, key) in keys.iter().enumerate() {
            assert_eq!(decoded[idx].0, idx);
            assert_eq!(decoded[idx].1.as_str(), *key);
            assert_eq!(packed.find(key), Some(idx), "missing key {key:?} at {idx}");
        }
        assert_eq!(packed.materialize(), keys);

        assert_eq!(packed.find(""), keys.binary_search(&"").ok());
        assert_eq!(packed.find("\x00"), keys.binary_search(&"\x00").ok());
        assert_eq!(packed.find("\u{10ffff}"), keys.binary_search(&"\u{10ffff}").ok());
        for key in keys {
            let mut probe = String::from(*key);
            probe.push('\x00');
            assert_eq!(packed.find(&probe), keys.binary_search(&probe.as_str()).ok());
            probe.pop();
            probe.push('~');
            assert_eq!(packed.find(&probe), keys.binary_search(&probe.as_str()).ok());
            if let Some(last) = key.chars().next_back() {
                let shorter = &key[..key.len() - last.len_utf8()];
                assert_eq!(packed.find(shorter), keys.binary_search(&shorter).ok());
            }
        }
    }

    #[test]
    fn block_boundaries_round_trip() {
        for count in [0usize, 1, 2, 15, 16, 17, 31, 32, 33, 48, 49, 64, 65] {
            let owned: Vec<String> = (0..count).map(|i| format!("section.group.key_{i:04}")).collect();
            let refs: Vec<&str> = owned.iter().map(String::as_str).collect();
            verify_all(&refs);
            let (checkpoints, _) = encode(&refs).expect("encode");
            assert_eq!(checkpoints.len(), count.div_ceil(BLOCK_SIZE));
        }
    }

    #[test]
    fn prefixes_long_keys_and_utf8() {
        let mut owned: Vec<String> = [
            "",
            "a",
            "ab",
            "abc",
            "abd",
            "b",
            "caf\u{00e8}",
            "caf\u{00e9}",
            "caf\u{00ea}",
            "prefix.0",
            "prefix.1",
            "prefix.10",
            "prefix.2",
            "quote\"slash\\space ",
            "\u{65e5}\u{672c}\u{8a9e}a",
            "\u{65e5}\u{672c}\u{8a9e}b",
            "\u{1f600}",
            "\u{1f601}",
            "\u{1f602}",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();
        owned.push(format!("{}.alpha", "p".repeat(100)));
        owned.push(format!("{}.beta", "p".repeat(100)));
        owned.push(format!("{}.alpha", "p".repeat(300)));
        owned.push(format!("{}.beta", "p".repeat(300)));
        owned.push(format!("{}.{}", "q".repeat(128), "r".repeat(260)));
        owned.sort();
        owned.dedup();
        let refs: Vec<&str> = owned.iter().map(String::as_str).collect();
        verify_all(&refs);
    }

    #[test]
    fn lcp_differential_against_binary_search() {
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        let mut next_u32 = || -> u32 {
            seed = seed
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            (seed >> 32) as u32
        };
        let mut owned: Vec<String> = Vec::with_capacity(512);
        owned.push(String::new());
        for _ in 0..511 {
            let ns = next_u32() % 6;
            let len = (next_u32() % 28) as usize;
            let mut key = format!("ns{ns}.");
            for _ in 0..len {
                let ch = match next_u32() % 8 {
                    0 => '.',
                    1 => '_',
                    n => char::from(b'a' + (n - 2) as u8),
                };
                key.push(ch);
            }
            owned.push(key);
        }
        owned.sort();
        owned.dedup();
        let refs: Vec<&str> = owned.iter().map(String::as_str).collect();
        verify_all(&refs);
    }

    #[test]
    fn varint_round_trip_and_malformed_streams() {
        for value in [0u32, 1, 127, 128, 129, 254, 255, 256, 16_383, 16_384, u32::MAX - 1, u32::MAX] {
            let mut buf: Vec<u8> = Vec::new();
            encode_varint(&mut buf, value);
            let mut pos = 0usize;
            assert_eq!(decode_varint(&buf, &mut pos), Some(value as usize));
            assert_eq!(pos, buf.len());
        }
        for bad in [
            &b""[..],
            b"\x80",
            b"\xff\xff\xff\xff",
            b"\xff\xff\xff\xff\x10",
            b"\x80\x80\x80\x80\x80\x00",
        ] {
            let mut pos = 0usize;
            assert_eq!(decode_varint(bad, &mut pos), None);
        }

        let empty_cp = PackedKeys::new(&[], b"", u32::MAX);
        assert_eq!(empty_cp.find("a"), None);
        assert!(empty_cp.materialize().is_empty());
        let mut seen = 0usize;
        empty_cp.for_each_key(|_, _| seen += 1);
        assert_eq!(seen, 0);

        for bad in [
            PackedKeys::new(&[0], b"\x01\x01a", 1),
            PackedKeys::new(&[0], b"\x00\x01a\x02\x01b", 2),
            PackedKeys::new(&[0], b"\x00\x05abc", 1),
            PackedKeys::new(&[99], b"\x00\x01a", 1),
        ] {
            assert_eq!(bad.find("b"), None);
        }

        let invalid_utf8 = PackedKeys::new(&[0], b"\x00\x02\xff\xfe", 1);
        let mut utf8_count = 0usize;
        invalid_utf8.for_each_key(|_, _| utf8_count += 1);
        assert_eq!(utf8_count, 0);
        assert!(invalid_utf8.materialize().is_empty());

        let non_max = PackedKeys::new(&[0], b"\x00\x03abc\x00\x03abd\x00\x04abde", 3);
        assert_eq!(non_max.find("abc"), Some(0));
        assert_eq!(non_max.find("abd"), Some(1));
        assert_eq!(non_max.find("abde"), Some(2));
        assert_eq!(non_max.find("abe"), None);
    }

    #[test]
    fn catalog_new_packed_matches_slice_and_lazily_unpacks() {
        static EMPTY: Catalog = Catalog::new_packed(PackedKeys::new(&[], b"", 0), &[], &[], &[], &[]);
        assert_eq!(EMPTY.key_count(), 0);
        assert_eq!(EMPTY.find_key(""), None);
        assert!(EMPTY.keys().is_empty());

        static KEYS: [&str; 3] = ["app.close", "app.open", "caf\u{00e9}"];
        static PACKED_KEYS: PackedKeys = PackedKeys::new(
            &[0],
            b"\x00\x09app.close\x04\x04open\x00\x05caf\xc3\xa9",
            3,
        );
        static EN_SPANS: [[u8; 8]; 3] = [span(0, 5), span(5, 4), span(9, 6)];
        static FR_SPANS: [[u8; 8]; 3] = [span(0, 6), span(6, 6), span(12, 4)];
        static LOCALES: [LocaleInfo; 3] = [
            LocaleInfo::new("en", "en", "English", false),
            LocaleInfo::new("fr", "fr", "Fran\u{00e7}ais", false),
            LocaleInfo::new("de", "de", "Deutsch", false),
        ];
        static SLICE_MSGS: [Messages; 3] = [
            Messages::new("CloseOpenCoffee", EN_SPANS.as_flattened()),
            Messages::later(),
            Messages::later(),
        ];
        static PACKED_MSGS: [Messages; 3] = [
            Messages::new("CloseOpenCoffee", EN_SPANS.as_flattened()),
            Messages::later(),
            Messages::later(),
        ];
        static SLICE_CAT: Catalog = Catalog::new(&KEYS, &[], &[], &LOCALES, &SLICE_MSGS);
        static PACKED_CAT: Catalog =
            Catalog::new_packed(PACKED_KEYS, &[], &[], &LOCALES, &PACKED_MSGS);

        assert_eq!(SLICE_CAT.key_count(), 3);
        assert_eq!(PACKED_CAT.key_count(), 3);
        for key in KEYS {
            let expected = Some(Key::named(&KEYS, key));
            assert_eq!(SLICE_CAT.find_key(key), expected);
            assert_eq!(PACKED_CAT.find_key(key), expected);
        }
        assert_eq!(SLICE_CAT.find_key("app.missing"), None);
        assert_eq!(PACKED_CAT.find_key("app.missing"), None);

        assert!(PACKED_CAT.load_blob(1, "FermerOuvrirCafe", &[0; 16]).is_err());
        assert_eq!(PACKED_CAT.load_blob(1, "FermerOuvrirCafe", FR_SPANS.as_flattened()), Ok(()));
        assert_eq!(
            PACKED_CAT.load_json(2, "{\"app.open\":\"Oeffnen\",\"caf\u{00e9}\":\"Kaffee\",\"extra\":\"x\"}"),
            Ok(()),
        );
        let i18n = I18n::new(&PACKED_CAT);
        assert_eq!(i18n.text_in(0, Key::named(&KEYS, "app.close")), "Close");
        assert_eq!(i18n.text_in(1, Key::named(&KEYS, "app.open")), "Ouvrir");
        assert_eq!(i18n.text_in(2, Key::named(&KEYS, "app.open")), "Oeffnen");
        assert_eq!(i18n.text_in(2, Key::named(&KEYS, "caf\u{00e9}")), "Kaffee");
        assert_eq!(i18n.text_in(2, Key::named(&KEYS, "app.close")), "Close");

        let first = PACKED_CAT.keys();
        let second = PACKED_CAT.keys();
        assert_eq!(first, SLICE_CAT.keys());
        assert_eq!(first.as_ptr(), second.as_ptr());
    }

    #[cfg(feature = "codegen")]
    #[test]
    fn codegen_emits_packed_keys_and_keeps_const_keys() {
        let root = std::env::temp_dir().join(format!("rune-i18n-packed-cg-{}", std::process::id()));
        let layer = root.join("src/app");
        let out = root.join("out");
        std::fs::remove_dir_all(&root).ok();
        std::fs::create_dir_all(&layer).expect("create layer dir");
        std::fs::create_dir_all(&out).expect("create out dir");
        std::fs::write(
            root.join("src/locales.json"),
            "{\"layers\":[\"app\"],\"locales\":[{\"id\":\"en\",\"tag\":\"en\",\"label\":\"English\"}]}",
        )
        .expect("write locales.json");
        std::fs::write(layer.join("en.json"), "{\"a.one\":\"1\",\"a.other\":\"n\",\"b\":\"x\"}")
            .expect("write en.json");
        crate::codegen::generate(&root.join("src"), &out).expect("codegen::generate");
        let generated = std::fs::read_to_string(out.join("i18n.rs")).expect("read i18n.rs");
        assert!(generated.contains("pub const KEYS: &[&str] = &["));
        assert!(generated.contains(
            "static PACKED_KEYS: ::rune_i18n::PackedKeys = ::rune_i18n::PackedKeys::new("
        ));
        assert!(generated.contains(
            "::rune_i18n::Catalog::new_packed(PACKED_KEYS, PLURALS, &PLURAL_FORMS, &LOCALES, &MESSAGES);"
        ));
        std::fs::write(layer.join("en.json"), "{}").expect("write empty en.json");
        crate::codegen::generate(&root.join("src"), &out).expect("codegen empty");
        let empty = std::fs::read_to_string(out.join("i18n.rs")).expect("read empty i18n.rs");
        assert!(empty.contains("&[],\n    b\"\",\n    0,"));
        std::fs::remove_dir_all(&root).expect("cleanup");
    }
}
