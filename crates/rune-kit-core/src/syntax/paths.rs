//! The language Desktop's diffs and file views colour a file as, from its name.

use core::cmp::Ordering;

/// The Highlights language name for the file at `path` (`/` or `\` separated): the whole file
/// name (`Makefile`, `CMakeLists.txt`), else a two-part extension (`component.ts`), else the
/// extension, matched case-insensitively against Desktop's path table and Highlights' dedicated
/// language aliases (`.blood`, `.svg`, `.xsd`, `.cu`, `.c3`, `.zon`, `.gradle`, `.sbt`, `.edn`, ...),
/// falling back to `"auto"` (`Lang::AUTO`) for unrecognized code-like file extensions (`.capnp`,
/// `.purs`, `.jison`, `.soy`, ...).
///
/// Returns `None` for extensionless or license prose files (`LICENSE`, `LICENSE.MIT`,
/// `COPYING.LESSER`, `README`, `AUTHORS`, `CHANGELOG`, `CODEOWNERS`), editor backups (`foo.rs~`),
/// dotfiles without a base name (`.gitignore`, `.env`), and plain-text, subtitle, mail, tabular,
/// lock, flat-config, or binary extensions (`.txt`, `.log`, `.srt`, `.vtt`, `.eml`, `.ps`, `.csv`,
/// `.tsv`, `.lock`, `.ini`, `.cfg`, `.conf`, ...).
pub fn lang_for_path(path: &str) -> Option<&'static str> {
    let name = path.rsplit(['/', '\\']).next()?;
    if name.is_empty() || name.get(..5).is_some_and(|p| p.eq_ignore_ascii_case(".env.")) {
        return None;
    }
    if let Some(found) = lookup_name(name) {
        return (!found.is_empty()).then_some(found);
    }
    let trimmed = name.strip_prefix('.').unwrap_or(name);
    let (stem, rest) = trimmed.split_once('.')?;
    if stem.is_empty() {
        return None;
    }
    if rest.contains('.')
        && let Some(found) = lookup_lower(rest)
        && !found.is_empty()
    {
        return Some(found);
    }
    let ext = rest.rsplit_once('.').map_or(rest, |(_, e)| e);
    match lookup_lower(ext) {
        Some(found) if !found.is_empty() => return Some(found),
        None if is_code_extension(ext) => {
            if let Some(dedicated) = dedicated_lang_for_ext(ext) {
                return Some(dedicated);
            }
        }
        _ => {}
    }
    (!is_prose_stem(stem) && is_code_extension(ext)).then_some("auto")
}

fn lookup_name(name: &str) -> Option<&'static str> {
    let bytes = name.as_bytes();
    path_keys()
        .find(bytes)
        .or_else(|| find_upper_ignore_ascii_case(bytes))
        .map(path_val)
}

fn lookup_lower(key: &str) -> Option<&'static str> {
    path_keys().find_ascii_lower(key.as_bytes()).map(path_val)
}

fn find_upper_ignore_ascii_case(name: &[u8]) -> Option<usize> {
    if name.len() <= 1 || name.len() > MAX_KEY_LEN {
        return None;
    }
    let table = path_keys();
    let mut pos = usize::from(table.block_offs[0]);
    let mut buf = [0u8; MAX_KEY_LEN];
    for idx in 0..PATH_UPPER_END {
        let (shared, suffix_len, suffix_start) = table.decode_span(idx, pos);
        let suffix_end = suffix_start + suffix_len;
        let len = shared + suffix_len;
        buf[shared..len].copy_from_slice(&table.suffixes[suffix_start..suffix_end]);
        pos = suffix_end;
        if idx >= PATH_UPPER_START && len > 1 && buf[..len].eq_ignore_ascii_case(name) {
            return Some(idx);
        }
    }
    None
}

fn dedicated_lang_for_ext(ext: &str) -> Option<&'static str> {
    if ext.eq_ignore_ascii_case("blood") {
        return Some("blood");
    }
    #[cfg(feature = "syntax")]
    {
        let lang = rune_highlights::Lang::from_name(ext)?;
        (lang != rune_highlights::Lang::PLAIN).then(|| lang.name())
    }
    #[cfg(not(feature = "syntax"))]
    {
        let _ = ext;
        None
    }
}

#[inline]
fn is_prose_stem(stem: &str) -> bool {
    stem.eq_ignore_ascii_case("license") || stem.eq_ignore_ascii_case("copying")
}

fn is_code_extension(ext: &str) -> bool {
    if ext.is_empty() || ext.ends_with('~') || ext.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    non_code_keys().find_ascii_lower(ext.as_bytes()).is_none()
}

#[inline]
fn path_val(idx: usize) -> &'static str {
    val_by_id(usize::from(PATH_VAL_IDS[idx]))
}

#[inline]
fn val_by_id(val_id: usize) -> &'static str {
    if val_id == 0 {
        return "";
    }
    let slot = val_id - 1;
    let block = slot / VAL_BLOCK_SIZE;
    let mut start = usize::from(PATH_VAL_BLOCK_OFFS[block]);
    let mut i = block * VAL_BLOCK_SIZE;
    while i < slot {
        start += usize::from(PATH_VAL_LENS[i]);
        i += 1;
    }
    let len = usize::from(PATH_VAL_LENS[slot]);
    &PATH_VALS_POOL[start..start + len]
}

/// Borrowed view over a 32-entry restart-block front-coded byte-string table.
///
/// Each header byte stores `(shared_prefix << 4) | (suffix_len - 1)` with `shared_prefix <= 15`.
/// A low nibble of `0x0F` escapes `suffix_len >= 16`, storing `suffix_len as u8` as the leading
/// byte before that entry's suffix payload.
#[derive(Clone, Copy)]
struct FrontCodedRef<'a> {
    headers: &'a [u8],
    suffixes: &'a [u8],
    block_offs: &'a [u16],
}

impl<'a> FrontCodedRef<'a> {
    #[inline]
    fn decode_span(&self, idx: usize, pos: usize) -> (usize, usize, usize) {
        let hdr = usize::from(self.headers[idx]);
        let shared = hdr >> 4;
        let low = hdr & KEY_SUFFIX_ESCAPE;
        if low == KEY_SUFFIX_ESCAPE {
            (shared, usize::from(self.suffixes[pos]), pos + 1)
        } else {
            (shared, low + 1, pos)
        }
    }

    #[inline]
    fn block_first(&self, block: usize) -> &'a [u8] {
        let idx = block * KEY_BLOCK_SIZE;
        let pos = usize::from(self.block_offs[block]);
        let (_shared, len, start) = self.decode_span(idx, pos);
        &self.suffixes[start..start + len]
    }

    fn find(&self, needle: &[u8]) -> Option<usize> {
        if needle.is_empty() || needle.len() > MAX_KEY_LEN {
            return None;
        }
        let mut lo = 0usize;
        let mut hi = self.block_offs.len();
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            match self.block_first(mid).cmp(needle) {
                Ordering::Less => lo = mid + 1,
                Ordering::Greater => hi = mid,
                Ordering::Equal => return Some(mid * KEY_BLOCK_SIZE),
            }
        }
        if lo == 0 {
            return None;
        }
        let block = lo - 1;
        let start_idx = block * KEY_BLOCK_SIZE;
        let end_idx = (start_idx + KEY_BLOCK_SIZE).min(self.headers.len());
        let mut pos = usize::from(self.block_offs[block]);
        let mut buf = [0u8; MAX_KEY_LEN];
        let (_shared, first_len, first_start) = self.decode_span(start_idx, pos);
        let first_end = first_start + first_len;
        buf[..first_len].copy_from_slice(&self.suffixes[first_start..first_end]);
        pos = first_end;
        for idx in start_idx + 1..end_idx {
            let (shared, suffix_len, suffix_start) = self.decode_span(idx, pos);
            let suffix_end = suffix_start + suffix_len;
            let len = shared + suffix_len;
            buf[shared..len].copy_from_slice(&self.suffixes[suffix_start..suffix_end]);
            pos = suffix_end;
            match buf[..len].cmp(needle) {
                Ordering::Less => {}
                Ordering::Greater => return None,
                Ordering::Equal => return Some(idx),
            }
        }
        None
    }

    fn find_ascii_lower(&self, raw: &[u8]) -> Option<usize> {
        let len = raw.len();
        if len == 0 || len > MAX_KEY_LEN {
            return None;
        }
        let mut lower = [0u8; MAX_KEY_LEN];
        for (dst, &src) in lower.iter_mut().zip(raw) {
            *dst = src.to_ascii_lowercase();
        }
        self.find(&lower[..len])
    }

    #[cfg(test)]
    fn decode_at(&self, target: usize, buf: &mut [u8; MAX_KEY_LEN]) -> usize {
        let block = target / KEY_BLOCK_SIZE;
        let start_idx = block * KEY_BLOCK_SIZE;
        let mut pos = usize::from(self.block_offs[block]);
        let mut len = 0usize;
        for idx in start_idx..=target {
            let (shared, suffix_len, suffix_start) = self.decode_span(idx, pos);
            let suffix_end = suffix_start + suffix_len;
            len = shared + suffix_len;
            buf[shared..len].copy_from_slice(&self.suffixes[suffix_start..suffix_end]);
            pos = suffix_end;
        }
        len
    }
}

#[inline]
fn path_keys() -> FrontCodedRef<'static> {
    FrontCodedRef {
        headers: &PATH_KEY_HEADERS,
        suffixes: &PATH_KEY_SUFFIXES,
        block_offs: &PATH_KEY_BLOCK_OFFS,
    }
}

#[inline]
fn non_code_keys() -> FrontCodedRef<'static> {
    FrontCodedRef {
        headers: &NON_CODE_HEADERS,
        suffixes: &NON_CODE_SUFFIXES,
        block_offs: &NON_CODE_BLOCK_OFFS,
    }
}

const KEY_BLOCK_SIZE: usize = 32;
const KEY_SUFFIX_ESCAPE: usize = 0x0F;
const MAX_KEY_LEN: usize = 32;
const VAL_BLOCK_SIZE: usize = 16;

const PATH_COUNT: usize = 357;
const PATH_UPPER_START: usize = 1;
const PATH_UPPER_END: usize = 23;
const PATH_VAL_COUNT: usize = 167;
const NON_CODE_COUNT: usize = 186;

struct PackedFrontCoded<const N: usize, const S: usize, const B: usize> {
    headers: [u8; N],
    suffixes: [u8; S],
    block_offs: [u16; B],
}

struct PackedValIndex<const M: usize, const B: usize> {
    block_offs: [u16; B],
    lens: [u8; M],
}

const fn bytes_lt(
    pool: &[u8],
    a_start: usize,
    a_end: usize,
    b_start: usize,
    b_end: usize,
) -> bool {
    let a_len = a_end - a_start;
    let b_len = b_end - b_start;
    let min_len = if a_len < b_len { a_len } else { b_len };
    let mut i = 0usize;
    while i < min_len {
        let a = pool[a_start + i];
        let b = pool[b_start + i];
        if a != b {
            return a < b;
        }
        i += 1;
    }
    a_len < b_len
}

const fn shared_prefix_len(
    pool: &[u8],
    prev_start: usize,
    prev_end: usize,
    start: usize,
    end: usize,
) -> usize {
    let prev_len = prev_end - prev_start;
    let len = end - start;
    let lim = if prev_len < len { prev_len } else { len };
    let mut shared = 0usize;
    while shared < lim && pool[prev_start + shared] == pool[start + shared] {
        shared += 1;
    }
    if shared > 15 {
        shared = 15;
    }
    shared
}

const fn front_coded_suffix_len(pool: &[u8], offs: &[u16], count: usize) -> usize {
    assert!(offs.len() == count + 1, "offset table length mismatch");
    assert!(offs[0] == 0, "pool offsets must start at 0");
    assert!(offs[count] as usize == pool.len(), "pool offsets must end at pool length");
    let mut total = 0usize;
    let mut prev_start = 0usize;
    let mut prev_end = 0usize;
    let mut i = 0usize;
    while i < count {
        let start = offs[i] as usize;
        let end = offs[i + 1] as usize;
        assert!(start < end, "empty or decreasing pool entry");
        let len = end - start;
        assert!(len <= MAX_KEY_LEN, "key exceeds MAX_KEY_LEN");
        if i > 0 {
            assert!(
                bytes_lt(pool, prev_start, prev_end, start, end),
                "pool keys must be strictly sorted",
            );
        }
        let shared = if i % KEY_BLOCK_SIZE == 0 {
            0
        } else {
            shared_prefix_len(pool, prev_start, prev_end, start, end)
        };
        let suffix_len = len - shared;
        assert!(suffix_len > 0, "suffix length must be positive");
        assert!(suffix_len <= u8::MAX as usize, "suffix length exceeds u8::MAX");
        if suffix_len >= 16 {
            total += 1;
        }
        total += suffix_len;
        prev_start = start;
        prev_end = end;
        i += 1;
    }
    total
}

const fn pack_front_coded<const N: usize, const S: usize, const B: usize>(
    pool: &[u8],
    offs: &[u16],
) -> PackedFrontCoded<N, S, B> {
    assert!(offs.len() == N + 1, "offset table length mismatch");
    assert!(B == N.div_ceil(KEY_BLOCK_SIZE), "block count mismatch");
    assert!(S <= u16::MAX as usize, "suffix pool exceeds u16::MAX");
    let mut headers = [0u8; N];
    let mut suffixes = [0u8; S];
    let mut block_offs = [0u16; B];
    let mut pos = 0usize;
    let mut prev_start = 0usize;
    let mut prev_end = 0usize;
    let mut i = 0usize;
    while i < N {
        let start = offs[i] as usize;
        let end = offs[i + 1] as usize;
        assert!(start < end, "empty or decreasing pool entry");
        let len = end - start;
        assert!(len <= MAX_KEY_LEN, "key exceeds MAX_KEY_LEN");
        if i > 0 {
            assert!(
                bytes_lt(pool, prev_start, prev_end, start, end),
                "pool keys must be strictly sorted",
            );
        }
        let shared = if i % KEY_BLOCK_SIZE == 0 {
            block_offs[i / KEY_BLOCK_SIZE] = pos as u16;
            0
        } else {
            shared_prefix_len(pool, prev_start, prev_end, start, end)
        };
        let suffix_len = len - shared;
        assert!(suffix_len > 0, "suffix length must be positive");
        assert!(suffix_len <= u8::MAX as usize, "suffix length exceeds u8::MAX");
        let low = if suffix_len >= 16 {
            suffixes[pos] = suffix_len as u8;
            pos += 1;
            KEY_SUFFIX_ESCAPE
        } else {
            suffix_len - 1
        };
        headers[i] = ((shared << 4) | low) as u8;
        let mut k = 0usize;
        while k < suffix_len {
            suffixes[pos + k] = pool[start + shared + k];
            k += 1;
        }
        pos += suffix_len;
        prev_start = start;
        prev_end = end;
        i += 1;
    }
    assert!(pos == S, "packed suffix length mismatch");
    PackedFrontCoded { headers, suffixes, block_offs }
}

const fn pack_val_index<const M: usize, const B: usize>(
    pool: &[u8],
    offs: &[u16],
) -> PackedValIndex<M, B> {
    assert!(offs.len() == M + 2, "value offset table length mismatch");
    assert!(B == M.div_ceil(VAL_BLOCK_SIZE), "value block count mismatch");
    assert!(offs[0] == 0 && offs[1] == 0, "value id 0 must be empty");
    assert!(offs[M + 1] as usize == pool.len(), "value offsets must end at pool length");
    let mut block_offs = [0u16; B];
    let mut lens = [0u8; M];
    let mut i = 0usize;
    while i < M {
        let start = offs[i + 1] as usize;
        let end = offs[i + 2] as usize;
        assert!(start < end, "non-zero value entry must be non-empty");
        if i > 0 {
            assert!(
                bytes_lt(pool, offs[i] as usize, start, start, end),
                "value pool must be strictly sorted",
            );
        }
        let len = end - start;
        assert!(len <= u8::MAX as usize, "value length exceeds u8::MAX");
        if i % VAL_BLOCK_SIZE == 0 {
            block_offs[i / VAL_BLOCK_SIZE] = offs[i + 1];
        }
        lens[i] = len as u8;
        i += 1;
    }
    PackedValIndex { block_offs, lens }
}

const PATH_KEY_BLOCK_COUNT: usize = PATH_COUNT.div_ceil(KEY_BLOCK_SIZE);
const PATH_KEY_SUFFIX_LEN: usize =
    front_coded_suffix_len(PATH_KEYS_POOL.as_bytes(), &PATH_KEY_OFFS, PATH_COUNT);
const PATH_KEY_PACKED: PackedFrontCoded<PATH_COUNT, PATH_KEY_SUFFIX_LEN, PATH_KEY_BLOCK_COUNT> =
    pack_front_coded(PATH_KEYS_POOL.as_bytes(), &PATH_KEY_OFFS);
static PATH_KEY_HEADERS: [u8; PATH_COUNT] = PATH_KEY_PACKED.headers;
static PATH_KEY_SUFFIXES: [u8; PATH_KEY_SUFFIX_LEN] = PATH_KEY_PACKED.suffixes;
static PATH_KEY_BLOCK_OFFS: [u16; PATH_KEY_BLOCK_COUNT] = PATH_KEY_PACKED.block_offs;

const PATH_VAL_NONZERO: usize = PATH_VAL_COUNT - 1;
const PATH_VAL_BLOCK_COUNT: usize = PATH_VAL_NONZERO.div_ceil(VAL_BLOCK_SIZE);
const PATH_VAL_PACKED: PackedValIndex<PATH_VAL_NONZERO, PATH_VAL_BLOCK_COUNT> =
    pack_val_index(PATH_VALS_POOL.as_bytes(), &PATH_VAL_OFFS);
static PATH_VAL_BLOCK_OFFS: [u16; PATH_VAL_BLOCK_COUNT] = PATH_VAL_PACKED.block_offs;
static PATH_VAL_LENS: [u8; PATH_VAL_NONZERO] = PATH_VAL_PACKED.lens;

const NON_CODE_BLOCK_COUNT: usize = NON_CODE_COUNT.div_ceil(KEY_BLOCK_SIZE);
const NON_CODE_SUFFIX_LEN: usize =
    front_coded_suffix_len(NON_CODE_POOL.as_bytes(), &NON_CODE_OFFS, NON_CODE_COUNT);
const NON_CODE_PACKED: PackedFrontCoded<
    NON_CODE_COUNT,
    NON_CODE_SUFFIX_LEN,
    NON_CODE_BLOCK_COUNT,
> = pack_front_coded(NON_CODE_POOL.as_bytes(), &NON_CODE_OFFS);
static NON_CODE_HEADERS: [u8; NON_CODE_COUNT] = NON_CODE_PACKED.headers;
static NON_CODE_SUFFIXES: [u8; NON_CODE_SUFFIX_LEN] = NON_CODE_PACKED.suffixes;
static NON_CODE_BLOCK_OFFS: [u16; NON_CODE_BLOCK_COUNT] = NON_CODE_PACKED.block_offs;

const _: () = {
    assert!(PATH_KEYS_POOL.len() <= u16::MAX as usize);
    assert!(PATH_VALS_POOL.len() <= u16::MAX as usize);
    assert!(NON_CODE_POOL.len() <= u16::MAX as usize);
    assert!(PATH_VAL_COUNT <= u8::MAX as usize + 1);
    assert!(PATH_UPPER_START <= PATH_UPPER_END && PATH_UPPER_END <= KEY_BLOCK_SIZE);
};

/// Compile-time source keys for Desktop's diff and file-view language lookup (Pierre's
/// `getFiletypeFromFileName`, `@pierre/diffs` 1.6.1), strictly sorted and packed at compile time
/// into [`PATH_KEY_HEADERS`], [`PATH_KEY_SUFFIXES`], and [`PATH_KEY_BLOCK_OFFS`] (never referenced
/// at runtime); value ID `0` is `""` where Highlights has no lexer, so the file draws plain.
const PATH_KEYS_POOL: &str = concat!(
    "1cAppraisalsBUCKBUILDBerksfileBrewfileCMakeLists.txtCODEOWNERSCOMMIT_EDITMSGCapfileDanger",
    "fileDockerfileGemfileGuardfileMakefilePPACKAGERRakefileThorfileTiltfileVagrantfileWORKSPA",
    "CEabapadaadbadoadocadsaplapplescriptaraarbasasciidocasmastroawkbalbasbashbatbazelbebeanco",
    "untbibbicepblade.phpbslbuilderbxlbzlbzlmodccairocblcccdccfgcjsclclarcljcljccljsclscmakecm",
    "dcobcobolcoffeecomponent.htmlcomponent.tsconfconfigcppcqlcrcscshtmlcsscsvctscuecxxcypcyph",
    "erddartdaxdesktopdevicediffdmdodockerfiledtaedgeelelmenverberlexexsff03f08f18f77f90f95fea",
    "turefishfnlforfragfsfsifsxftlfxgdgdshadergemspecgit-rebase-todogjsgleamglslgnuplotgogpgql",
    "graphqlgroovygsgtsgvyhhackhamlhandlebarshbshclhhhjsonhlslhpphrlhshtaccesshtmhtmlhttphxhxm",
    "lhyimbainij2jadejavajbuilderjinjajinja2jisonjljsjsonjson5jsoncjsonljsonnetjssmjsxkqlktkts",
    "leanlesslhslibsonnetliquidlisplitllloglogolspltxlualuaummakefilemarkdownmarkomatmdmdcmdxm",
    "ediawikimermaidmipsmjsmkmlmlimllmlymmmmdmojomovemtsnarnbnfnimnimblenimsnixnuodinpp6paspat",
    "chpcssphpphtmlplpl6plspltpmpopodspecpolarpotpotxpppqpqmprismapropropertiesprotops1psd1psm",
    "1pugpurspypyipywqlqmlqmldirqssrrablrakerakurazorrbrbwregregexrelresrestrktrktlrqrsrstruss",
    "assassscscalascmscptscsssdblserviceshshadershadergraphskysldsocketsolsoysparqlsplsqlsssts",
    "tarstystylstylussvsveltesvhswiftttalontasltcltempltextftfvarstimertomltrestriggertstsptsv",
    "tsxttltwigtypvvalavapivbvbsvertvhvhdvhdlvimvine.tsvuevvvywasmwatwgslwikiwitwlwyxmlxslxslt",
    "yamlymlzigzszsh\u{1F525}",
);

const PATH_KEY_OFFS: [u16; PATH_COUNT + 1] = [
    0, 2, 12, 16, 21, 30, 38, 52, 62, 76, 83, 93, 103, 110, 119, 127, 128, 135, 136, 144, 152,
    160, 171, 180, 184, 187, 190, 193, 197, 200, 203, 214, 217, 220, 222, 230, 233, 238, 241, 244,
    247, 251, 254, 259, 261, 270, 273, 278, 287, 290, 297, 300, 303, 309, 310, 315, 318, 320, 323,
    326, 329, 331, 335, 338, 342, 346, 349, 354, 357, 360, 365, 371, 385, 397, 401, 407, 410, 413,
    415, 417, 423, 426, 429, 432, 435, 438, 441, 447, 448, 452, 455, 462, 468, 472, 474, 476, 486,
    489, 493, 495, 498, 501, 504, 507, 509, 512, 513, 516, 519, 522, 525, 528, 531, 538, 542, 545,
    548, 552, 554, 557, 560, 563, 565, 567, 575, 582, 597, 600, 605, 609, 616, 618, 620, 623, 630,
    636, 638, 641, 644, 645, 649, 653, 663, 666, 669, 671, 676, 680, 683, 686, 688, 696, 699, 703,
    707, 709, 713, 715, 719, 722, 724, 728, 732, 740, 745, 751, 756, 758, 760, 764, 769, 774, 779,
    786, 790, 793, 796, 798, 801, 805, 809, 812, 821, 827, 831, 834, 836, 839, 843, 846, 849, 852,
    856, 857, 865, 873, 878, 881, 883, 886, 889, 898, 905, 909, 912, 914, 916, 919, 922, 925, 927,
    930, 934, 938, 941, 944, 946, 948, 951, 957, 961, 964, 966, 970, 971, 973, 976, 981, 985, 988,
    993, 995, 998, 1001, 1004, 1006, 1008, 1015, 1020, 1023, 1027, 1029, 1031, 1034, 1040, 1043,
    1053, 1058, 1061, 1065, 1069, 1072, 1076, 1078, 1081, 1084, 1086, 1089, 1095, 1098, 1099,
    1103, 1107, 1111, 1116, 1118, 1121, 1124, 1129, 1132, 1135, 1139, 1142, 1146, 1148, 1150,
    1153, 1155, 1156, 1159, 1163, 1165, 1170, 1173, 1177, 1181, 1185, 1192, 1194, 1200, 1211,
    1214, 1217, 1223, 1226, 1229, 1235, 1238, 1241, 1243, 1245, 1249, 1252, 1256, 1262, 1264,
    1270, 1273, 1278, 1279, 1284, 1288, 1291, 1296, 1299, 1301, 1307, 1312, 1316, 1320, 1327,
    1329, 1332, 1335, 1338, 1341, 1345, 1348, 1349, 1353, 1357, 1359, 1362, 1366, 1368, 1371,
    1375, 1378, 1385, 1388, 1390, 1392, 1396, 1399, 1403, 1407, 1410, 1412, 1414, 1417, 1420,
    1424, 1428, 1431, 1434, 1436, 1439, 1443,
];

/// Deduplicated sorted language names referenced by `PATH_VAL_IDS` via [`PATH_VAL_BLOCK_OFFS`] and
/// [`PATH_VAL_LENS`]; ID `0` is `""`. Kept contiguous so [`lang_for_path`] returns `&'static str`.
const PATH_VALS_POOL: &str = concat!(
    "abapadaangular-htmlangular-tsaplapplescriptasmastroawkballerinabeancountberrybibtexbicepb",
    "ladebslccadencecairoclojurecmakecmdcobolcodeqlcoffeecommon-lispcppcsharpcsscuecypherddart",
    "daxdiffdockerfiledream-makerelixirelmemacs-lisperberlangf03f08f77fishfluentfortran-fixed-",
    "formfortran-free-formfsharpgdresourcegdscriptgdshadergit-commitgit-rebasegleamglimmer-jsg",
    "limmer-tsglslgnuplotgographqlgroovyhackhamlhandlebarshaskellhaxehclhjsonhlslhtmlimbajavaj",
    "avascriptjinjajsonjson5jsoncjsonljsonnetjsxjuliakotlinktskustoleanlessliquidlispllvmlualu",
    "aumakefilemarkdownmarkomatlabmdxmermaidmovenimnixnushellobjective-cppocamlodinpascalperlp",
    "hppowerquerypowershellprismaprotobufpugpythonqmlrrakurazorregexprubyrustsassassscalaschem",
    "escsssdblshaderlabshellscriptsmalltalksoliditysparqlsplunksqlstylussvelteswifttalonscript",
    "tcltempltextftfvarstomltsxturtletwigtypescripttypstvvbverilogvhdlvimlvuewasmwgslwitwolfra",
    "mxmlyamlymlzenscriptzigzsh",
);

const PATH_VAL_OFFS: [u16; PATH_VAL_COUNT + 1] = [
    0, 0, 4, 7, 19, 29, 32, 43, 46, 51, 54, 63, 72, 77, 83, 88, 93, 96, 97, 104, 109, 116, 121,
    124, 129, 135, 141, 152, 155, 161, 164, 167, 173, 174, 178, 181, 185, 195, 206, 212, 215, 225,
    228, 234, 237, 240, 243, 247, 253, 271, 288, 294, 304, 312, 320, 330, 340, 345, 355, 365, 369,
    376, 378, 385, 391, 395, 399, 409, 416, 420, 423, 428, 432, 436, 440, 444, 454, 459, 463, 468,
    473, 478, 485, 488, 493, 499, 502, 507, 511, 515, 521, 525, 529, 532, 536, 544, 552, 557, 563,
    566, 573, 577, 580, 583, 590, 603, 608, 612, 618, 622, 625, 635, 645, 651, 659, 662, 668, 671,
    672, 676, 681, 687, 691, 695, 698, 702, 707, 713, 717, 721, 730, 741, 750, 758, 764, 770, 773,
    779, 785, 790, 801, 804, 809, 812, 814, 820, 824, 827, 833, 837, 847, 852, 853, 855, 862, 866,
    870, 873, 877, 881, 884, 891, 894, 898, 901, 910, 913, 916,
];

static PATH_VAL_IDS: [u8; PATH_COUNT] = [
    16, 121, 115, 115, 121, 121, 21, 0, 54, 121, 121, 36, 121, 121, 94, 0, 115, 117, 121, 121, 115,
    121, 115, 1, 2, 2, 0, 0, 2, 5, 6, 64, 121, 0, 0, 7, 8, 9, 10, 0, 166, 22, 115, 12, 11, 13, 14,
    15, 16, 121, 115, 115, 115, 17, 19, 23, 27, 18, 0, 75, 90, 26, 20, 20, 20, 142, 21, 22, 23, 23,
    25, 3, 4, 0, 0, 27, 31, 121, 28, 119, 29, 0, 149, 30, 27, 0, 31, 32, 33, 34, 0, 0, 35, 37, 0,
    36, 0, 15, 40, 39, 0, 41, 42, 38, 38, 48, 43, 44, 49, 45, 49, 49, 0, 46, 20, 48, 59, 50, 50,
    50, 47, 71, 52, 53, 121, 55, 57, 56, 59, 60, 61, 60, 62, 62, 63, 0, 58, 63, 104, 64, 65, 66,
    66, 69, 27, 70, 71, 27, 42, 67, 0, 72, 72, 0, 68, 130, 20, 73, 0, 76, 114, 74, 121, 76, 76, 0,
    83, 75, 77, 78, 79, 80, 81, 0, 82, 86, 84, 85, 87, 88, 67, 81, 89, 90, 149, 91, 0, 0, 90, 142,
    92, 93, 0, 94, 95, 96, 97, 95, 0, 98, 0, 99, 7, 75, 94, 105, 105, 105, 105, 104, 99, 115, 100,
    149, 0, 0, 63, 101, 101, 101, 102, 103, 106, 107, 118, 107, 35, 29, 109, 109, 0, 118, 0, 0,
    108, 0, 121, 0, 0, 0, 0, 110, 0, 112, 0, 0, 113, 111, 111, 111, 114, 0, 115, 115, 115, 24, 116,
    0, 29, 117, 121, 121, 118, 119, 121, 121, 0, 120, 0, 51, 0, 26, 26, 133, 122, 0, 121, 0, 123,
    124, 125, 125, 126, 6, 127, 128, 0, 166, 129, 0, 115, 126, 0, 132, 0, 133, 134, 135, 126, 131,
    115, 142, 136, 136, 153, 137, 153, 138, 108, 139, 0, 140, 141, 142, 143, 144, 0, 145, 51, 0,
    149, 149, 0, 146, 147, 148, 150, 151, 28, 0, 152, 152, 59, 0, 154, 154, 155, 149, 156, 0, 115,
    157, 157, 158, 0, 159, 160, 0, 161, 161, 161, 162, 163, 165, 164, 166, 115,
];

#[cfg(all(test, feature = "syntax"))]
pub(super) fn non_code_extensions() -> &'static [&'static str] {
    static CACHE: std::sync::OnceLock<Vec<&'static str>> = std::sync::OnceLock::new();
    CACHE
        .get_or_init(|| {
            let table = non_code_keys();
            let mut buf = [0u8; MAX_KEY_LEN];
            (0..NON_CODE_COUNT)
                .map(|idx| -> &'static str {
                    let len = table.decode_at(idx, &mut buf);
                    let s = String::from(
                        core::str::from_utf8(&buf[..len])
                            .expect("non-code extension is valid UTF-8"),
                    );
                    Box::leak(s.into_boxed_str())
                })
                .collect()
        })
        .as_slice()
}

/// Compile-time source list of non-code extensions, strictly sorted and packed at compile time
/// into [`NON_CODE_HEADERS`], [`NON_CODE_SUFFIXES`], and [`NON_CODE_BLOCK_OFFS`] (never referenced
/// at runtime).
const NON_CODE_POOL: &str = concat!(
    "7zaaacadocaiapkarrowascasciidocaviavifavrobakbinbmpbz2cercfgchangelogcitationclassconfcon",
    "figcopyingcrtcsvdatdbdebderdesktopdevicedistdlldmgdocdockerignoredocxds_storedtadylibedit",
    "orconfigemlenveotepsepuberreslintignoreexampleexefeatherfeatureflacgifgitattributesgitign",
    "oregitkeepgitmodulesgpggzhtaccesshttpicnsicoignoreiniipaisojarjpegjpgkeyliblicenselocallo",
    "cklockbloglogslz4m4am4vmailmapmanmboxmdcmediawikimkvmovmp3mp4msinewsnoticenpmignoreoobjog",
    "goldopusorcorgorigotfoutp12parquetpatentspathpdfpempfxpkgplainplistpngpopodpotpotxpptpptx",
    "prettierignorepropertiespspsdpsvpubpycpydpyoqmldirrarreadmeregrejrestrlibrmetarpmrstrtfsa",
    "mpleservicesha256sha512sigsnapsosocketsqlitesqlite3srtssvsumswoswptartargettemptexitexttg",
    "ztiftifftimertmptodotsvttftxtvttwarwavwebmwebpwhlwikiwoffwoff2xlsxlsxxzzipzst",
);

const NON_CODE_OFFS: [u16; NON_CODE_COUNT + 1] = [
    0, 2, 3, 6, 10, 12, 15, 20, 23, 31, 34, 38, 42, 45, 48, 51, 54, 57, 60, 69, 77, 82, 86, 92, 99,
    102, 105, 108, 110, 113, 116, 123, 129, 133, 136, 139, 142, 154, 158, 166, 169, 174, 186, 189,
    192, 195, 198, 202, 205, 217, 224, 227, 234, 241, 245, 248, 261, 270, 277, 287, 290, 292, 300,
    304, 308, 311, 317, 320, 323, 326, 329, 333, 336, 339, 342, 349, 354, 358, 363, 366, 370, 373,
    376, 379, 386, 389, 393, 396, 405, 408, 411, 414, 417, 420, 424, 430, 439, 440, 443, 446, 449,
    453, 456, 459, 463, 466, 469, 472, 479, 486, 490, 493, 496, 499, 502, 507, 512, 515, 517, 520,
    523, 527, 530, 534, 548, 558, 560, 563, 566, 569, 572, 575, 578, 584, 587, 593, 596, 599, 603,
    607, 612, 615, 618, 621, 627, 634, 640, 646, 649, 653, 655, 661, 667, 674, 677, 680, 683, 686,
    689, 692, 698, 702, 706, 710, 713, 716, 720, 725, 728, 732, 735, 738, 741, 744, 747, 750, 754,
    758, 761, 765, 769, 774, 777, 781, 783, 786, 789,
];

#[cfg(test)]
mod tests {
    use super::{
        KEY_BLOCK_SIZE, MAX_KEY_LEN, NON_CODE_COUNT, NON_CODE_OFFS, NON_CODE_POOL, PATH_COUNT,
        PATH_KEY_OFFS, PATH_KEYS_POOL, PATH_UPPER_END, PATH_UPPER_START, PATH_VAL_BLOCK_COUNT,
        PATH_VAL_BLOCK_OFFS, PATH_VAL_COUNT, PATH_VAL_IDS, PATH_VAL_LENS, PATH_VAL_NONZERO,
        PATH_VAL_OFFS, PATH_VALS_POOL, is_code_extension, lang_for_path, lookup_lower, lookup_name,
        non_code_keys, path_keys, path_val, val_by_id,
    };

    fn assert_pool_offsets(name: &str, pool: &str, offs: &[u16], strict: bool) {
        assert_eq!(offs[0], 0, "{name} must start at 0");
        assert_eq!(usize::from(offs[offs.len() - 1]), pool.len(), "{name} must end at pool len");
        for (i, pair) in offs.windows(2).enumerate() {
            let a = usize::from(pair[0]);
            let b = usize::from(pair[1]);
            assert!(a <= b, "{name} offset decreased at {i}: {a} > {b}");
            assert!(pool.is_char_boundary(a), "{name} offset {a} not on UTF-8 boundary");
            assert!(pool.is_char_boundary(b), "{name} offset {b} not on UTF-8 boundary");
            if strict {
                assert!(a < b, "{name} empty entry at {i}");
            }
        }
    }

    fn path_key_string(idx: usize) -> String {
        let mut buf = [0u8; MAX_KEY_LEN];
        let len = path_keys().decode_at(idx, &mut buf);
        String::from(core::str::from_utf8(&buf[..len]).expect("path key is valid UTF-8"))
    }

    fn non_code_string(idx: usize) -> String {
        let mut buf = [0u8; MAX_KEY_LEN];
        let len = non_code_keys().decode_at(idx, &mut buf);
        String::from(core::str::from_utf8(&buf[..len]).expect("non-code ext is valid UTF-8"))
    }

    #[test]
    fn packed_path_tables_invariants_and_round_trip() {
        assert_eq!(PATH_KEY_OFFS.len(), PATH_COUNT + 1);
        assert_eq!(PATH_VAL_OFFS.len(), PATH_VAL_COUNT + 1);
        assert_eq!(PATH_VAL_BLOCK_OFFS.len(), PATH_VAL_BLOCK_COUNT);
        assert_eq!(PATH_VAL_LENS.len(), PATH_VAL_NONZERO);
        assert_eq!(PATH_VAL_IDS.len(), PATH_COUNT);
        assert_eq!(NON_CODE_OFFS.len(), NON_CODE_COUNT + 1);
        assert!(PATH_UPPER_END <= KEY_BLOCK_SIZE);

        assert_pool_offsets("PATH_KEYS_POOL", PATH_KEYS_POOL, &PATH_KEY_OFFS, true);
        assert_pool_offsets("PATH_VALS_POOL", PATH_VALS_POOL, &PATH_VAL_OFFS, false);
        assert_pool_offsets("NON_CODE_POOL", NON_CODE_POOL, &NON_CODE_OFFS, true);

        // Value ID 0 is the empty plain-text sentinel; all remaining unique values are non-empty.
        assert_eq!(val_by_id(0), "");
        for i in 1..PATH_VAL_COUNT {
            let prev = val_by_id(i - 1);
            let curr = val_by_id(i);
            let expected =
                &PATH_VALS_POOL[usize::from(PATH_VAL_OFFS[i])..usize::from(PATH_VAL_OFFS[i + 1])];
            assert_eq!(curr, expected, "val_by_id mismatch at {i}");
            assert!(!curr.is_empty(), "empty value at non-zero id {i}");
            assert!(prev < curr, "PATH_VALS_POOL out of order at {i}: {prev:?} >= {curr:?}");
        }

        let mut prev_key = String::new();
        for i in 0..PATH_COUNT {
            assert!(usize::from(PATH_VAL_IDS[i]) < PATH_VAL_COUNT, "val id out of range at {i}");
            let k = path_key_string(i);
            let expected =
                &PATH_KEYS_POOL[usize::from(PATH_KEY_OFFS[i])..usize::from(PATH_KEY_OFFS[i + 1])];
            assert_eq!(k, expected, "front-coded path key mismatch at {i}");
            let v = path_val(i);
            if i > 0 {
                assert!(prev_key < k, "PATH_KEYS_POOL out of order at {i}");
            }
            let has_upper = k.bytes().any(|b| b.is_ascii_uppercase());
            let in_upper_range = (PATH_UPPER_START..PATH_UPPER_END).contains(&i);
            assert_eq!(has_upper, in_upper_range, "uppercase range mismatch at {i}: {k:?}");
            assert_eq!(lookup_name(&k), Some(v), "lookup_name mismatch for {k:?}");
            if !has_upper {
                assert_eq!(lookup_lower(&k), Some(v), "lookup_lower mismatch for {k:?}");
                assert_eq!(
                    lookup_lower(&k.to_ascii_uppercase()),
                    Some(v),
                    "lookup_lower upper mismatch for {k:?}"
                );
            }
            prev_key = k;
        }

        // Capitalized filenames match case-insensitively when len > 1; single-letter P/R do not.
        assert_eq!(path_key_string(PATH_UPPER_START), "Appraisals");
        assert_eq!(path_key_string(PATH_UPPER_END - 1), "WORKSPACE");
        assert_eq!(lookup_name("MAKEFILE"), Some("makefile"));
        assert_eq!(lookup_name("cmakelists.txt"), Some("cmake"));
        assert_eq!(lookup_name("codeowners"), Some(""));
        assert_eq!(lang_for_path("CODEOWNERS"), None);
        assert_eq!(lookup_name("P"), Some(""));
        assert_eq!(lookup_name("p"), Some("pascal"));
        assert_eq!(lookup_name("R"), Some("r"));
        assert_eq!(lookup_name("r"), Some("r"));
        assert_eq!(lang_for_path("src/main.\u{1F525}"), Some("python"));
        assert_eq!(lang_for_path("src/file.m"), Some("auto"));
        assert_eq!(lang_for_path("refs.bib"), Some("bibtex"));
        assert_eq!(lang_for_path("refs.BIB"), Some("bibtex"));
        assert_eq!(lookup_name(""), None);
        assert_eq!(lookup_name("zzzzzz"), None);

        let mut prev_ext = String::new();
        for i in 0..NON_CODE_COUNT {
            let ext = non_code_string(i);
            let expected =
                &NON_CODE_POOL[usize::from(NON_CODE_OFFS[i])..usize::from(NON_CODE_OFFS[i + 1])];
            assert_eq!(ext, expected, "front-coded non-code mismatch at {i}");
            if i > 0 {
                assert!(prev_ext < ext, "NON_CODE_POOL out of order at {i}");
            }
            assert!(!is_code_extension(&ext), "expected non-code ext {ext:?}");
            assert!(
                !is_code_extension(&ext.to_ascii_uppercase()),
                "expected non-code upper {ext:?}"
            );
            prev_ext = ext;
        }
        assert!(is_code_extension("rs"));
        assert!(is_code_extension("bib"));
        assert!(!is_code_extension(""));
        assert!(!is_code_extension("123"));
        assert!(!is_code_extension("rs~"));

        #[cfg(feature = "syntax")]
        {
            let list = super::non_code_extensions();
            assert_eq!(list.len(), NON_CODE_COUNT);
            for (i, &ext) in list.iter().enumerate() {
                assert_eq!(ext, non_code_string(i).as_str());
            }
        }
    }
}

#[cfg(test)]
#[path = "paths_fast_tests.rs"]
mod paths_fast_tests;
