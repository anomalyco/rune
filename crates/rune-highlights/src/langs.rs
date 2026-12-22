//! Highlights' language names and token types, from `languages.js` and `token-types.js` in
//! `@pierre/highlights` 0.7.0, packed into flat ASCII pools and block-16 `u16`/`u8` index tables.

use core::cmp::Ordering;

pub(crate) const ALIAS_COUNT: usize = 447;
pub(crate) const NAME_COUNT: usize = 191;
pub(crate) const TOKEN_COUNT: usize = 75;
const BLOCK_SIZE: usize = 16;
const ALIAS_BLOCK_COUNT: usize = ALIAS_COUNT.div_ceil(BLOCK_SIZE);
const TOKEN_BLOCK_COUNT: usize = TOKEN_COUNT.div_ceil(BLOCK_SIZE);

const _: () = {
    assert!(ALIAS_POOL.len() <= u16::MAX as usize);
    assert!(TOKEN_POOL.len() <= u16::MAX as usize);
    assert!(NAME_COUNT <= u8::MAX as usize);
    assert!(TOKEN_COUNT <= u8::MAX as usize);
    assert!(ALIAS_BLOCK_COUNT == 28);
    assert!(TOKEN_BLOCK_COUNT == 5);
    assert!(MAX_ALIAS_LEN == 18 && MAX_ALIAS_LEN <= u8::MAX as usize);
    assert!(MAX_TOKEN_LEN == 26 && MAX_TOKEN_LEN <= u8::MAX as usize);
    assert!(is_strictly_sorted_ascii_lower(ALIAS_POOL.as_bytes(), &ALIAS_OFFS));
};

struct PackedIndex<const N: usize, const B: usize> {
    block_offs: [u16; B],
    lens: [u8; N],
    max_len: usize,
}

const fn is_strictly_sorted_ascii_lower(pool: &[u8], offs: &[u16]) -> bool {
    let mut i = 0usize;
    while i + 1 < offs.len() {
        let start = offs[i] as usize;
        let end = offs[i + 1] as usize;
        if start >= end || end > pool.len() {
            return false;
        }
        let mut j = start;
        while j < end {
            if !pool[j].is_ascii() || pool[j].is_ascii_uppercase() {
                return false;
            }
            j += 1;
        }
        if i > 0 {
            let prev = offs[i - 1] as usize;
            let a_len = start - prev;
            let b_len = end - start;
            let min_len = if a_len < b_len { a_len } else { b_len };
            let mut k = 0usize;
            while k < min_len && pool[prev + k] == pool[start + k] {
                k += 1;
            }
            let lt = if k < min_len { pool[prev + k] < pool[start + k] } else { a_len < b_len };
            if !lt {
                return false;
            }
        }
        i += 1;
    }
    true
}

const fn pack_pool_index<const N: usize, const B: usize>(
    pool: &[u8],
    offs: &[u16],
) -> PackedIndex<N, B> {
    assert!(offs.len() == N + 1 && B == N.div_ceil(BLOCK_SIZE));
    assert!(offs[0] == 0 && offs[N] as usize == pool.len());
    let mut block_offs = [0u16; B];
    let mut lens = [0u8; N];
    let mut max_len = 0usize;
    let mut i = 0usize;
    while i < N {
        let start = offs[i] as usize;
        let end = offs[i + 1] as usize;
        assert!(start < end, "pool entry must be non-empty");
        let len = end - start;
        assert!(len <= u8::MAX as usize, "pool entry length exceeds u8::MAX");
        if len > max_len {
            max_len = len;
        }
        if i % BLOCK_SIZE == 0 {
            block_offs[i / BLOCK_SIZE] = offs[i];
        }
        lens[i] = len as u8;
        i += 1;
    }
    PackedIndex { block_offs, lens, max_len }
}

#[inline]
fn pool_entry(pool: &'static str, block_offs: &[u16], lens: &[u8], idx: usize) -> &'static str {
    let len = usize::from(lens[idx]);
    let block = idx / BLOCK_SIZE;
    let mut start = usize::from(block_offs[block]);
    for &entry_len in &lens[block * BLOCK_SIZE..idx] {
        start += usize::from(entry_len);
    }
    &pool[start..start + len]
}

#[inline]
fn alias_name(idx: usize) -> &'static str {
    pool_entry(ALIAS_POOL, &ALIAS_BLOCK_OFFS, &ALIAS_LENS, idx)
}

/// Looks up a language name or alias ignoring ASCII case, returning its lexer id.
pub(crate) fn lookup_alias_ignore_ascii_case(name: &str) -> Option<u8> {
    let bytes = name.as_bytes();
    if bytes.is_empty() || bytes.len() > MAX_ALIAS_LEN {
        return None;
    }
    let mut folded = [0u8; MAX_ALIAS_LEN];
    for (dst, &src) in folded.iter_mut().zip(bytes) {
        *dst = src.to_ascii_lowercase();
    }
    let needle = &folded[..bytes.len()];
    let pool = ALIAS_POOL.as_bytes();

    let mut lo = 0usize;
    let mut hi = ALIAS_BLOCK_COUNT;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let head = usize::from(ALIAS_BLOCK_OFFS[mid]);
        let len = usize::from(ALIAS_LENS[mid * BLOCK_SIZE]);
        match pool[head..head + len].cmp(needle) {
            Ordering::Less => lo = mid + 1,
            Ordering::Greater => hi = mid,
            Ordering::Equal => return Some(ALIAS_IDS[mid * BLOCK_SIZE]),
        }
    }
    if lo == 0 {
        return None;
    }

    let block = lo - 1;
    let first = block * BLOCK_SIZE;
    let end = (first + BLOCK_SIZE).min(ALIAS_COUNT);
    let mut offset = usize::from(ALIAS_BLOCK_OFFS[block]) + usize::from(ALIAS_LENS[first]);
    for i in first + 1..end {
        let len = usize::from(ALIAS_LENS[i]);
        match pool[offset..offset + len].cmp(needle) {
            Ordering::Less => offset += len,
            Ordering::Equal => return Some(ALIAS_IDS[i]),
            Ordering::Greater => return None,
        }
    }
    None
}

/// Iterates over every `(alias, lexer_id)` pair in sorted alias order.
pub(crate) fn aliases() -> impl Iterator<Item = (&'static str, u8)> {
    let mut offset = 0usize;
    ALIAS_LENS.iter().zip(ALIAS_IDS.iter()).map(move |(&len, &id)| {
        let start = offset;
        offset += usize::from(len);
        (&ALIAS_POOL[start..offset], id)
    })
}

/// Returns the canonical lexer name for `id` (`id < NAME_COUNT`).
#[inline]
pub(crate) fn name(id: usize) -> &'static str {
    alias_name(usize::from(NAME_ALIAS_IDX_TABLE[id]))
}

/// Returns the Zed capture name for token `id` (`id < TOKEN_COUNT`).
#[inline]
pub(crate) fn token(id: usize) -> &'static str {
    pool_entry(TOKEN_POOL, &TOKEN_BLOCK_OFFS, &TOKEN_LENS, id)
}

/// Looks up a token id by exact Zed capture name.
pub(crate) fn lookup_token(name: &str) -> Option<u8> {
    let needle = name.as_bytes();
    if needle.is_empty() || needle.len() > MAX_TOKEN_LEN {
        return None;
    }
    let pool = TOKEN_POOL.as_bytes();
    let mut offset = 0usize;
    for (i, &raw_len) in TOKEN_LENS.iter().enumerate() {
        let len = usize::from(raw_len);
        if len == needle.len() && &pool[offset..offset + len] == needle {
            return Some(i as u8);
        }
        offset += len;
    }
    None
}

const fn pool_bytes_eq(pool: &str, start: u16, end: u16, expected: &[u8]) -> bool {
    let start = start as usize;
    let end = end as usize;
    if end < start || end - start != expected.len() {
        return false;
    }
    let bytes = pool.as_bytes();
    let mut i = 0usize;
    while i < expected.len() {
        if bytes[start + i] != expected[i] {
            return false;
        }
        i += 1;
    }
    true
}

/// Compile-time equality check against the canonical name for `id`.
pub(crate) const fn name_bytes_eq(id: u8, expected: &[u8]) -> bool {
    let alias_idx = NAME_ALIAS_IDX[id as usize] as usize;
    pool_bytes_eq(ALIAS_POOL, ALIAS_OFFS[alias_idx], ALIAS_OFFS[alias_idx + 1], expected)
}

/// Compile-time equality check against the Zed capture name for token `id`.
pub(crate) const fn token_bytes_eq(id: u8, expected: &[u8]) -> bool {
    let idx = id as usize;
    pool_bytes_eq(TOKEN_POOL, TOKEN_OFFS[idx], TOKEN_OFFS[idx + 1], expected)
}

/// Every name and alias Highlights accepts (lowercase), strictly sorted and packed.
const ALIAS_POOL: &str = concat!(
    "1c1c-queryabapactionscriptactionscript-3adaadbadocadsahkahk1ahk2angular-htmlangular-tsapa",
    "cheapacheconfapexaplapplescriptaraas3asciidocasmassemblyastroautohotkeyawkbalballerinabas",
    "hbatbatchbatchfilebebeancountberrybibbibtexbicepbirdbird2bladebslcc#c++c3cadencecairocblc",
    "ccdcchapelchplcjsclclaritycljcljccljsclojurecmakecmdcobcobolcodeownerscodeqlcoffeecoffees",
    "criptcommon-lispcompconsolecontainerfilecoqcppcqlcrystalcscsharpcshtmlcsscsvctscucucumber",
    "cudacuecuhcxxcypherddartdaxdelphidesktopdiffdmdockerdockerfiledosdotenvdpkdprdream-makere",
    "dgeednelelispelixirelmemacs-lispenverberlerlangexexsff#f03f08f18f77f90f95featurefennelfis",
    "hfluentforfortranfortran-fixed-formfortran-free-formfragfsfsharpfsifsxftlgdgdresourcegdsc",
    "riptgdshadergdshaderincgeniegeomgherkingit-commitgit-rebasegjsgleamglimmer-jsglimmer-tsgl",
    "slgngnuplotgogodot-resourcegodot-shadergolanggpgqlgradlegraphqlgroovygroqgshgtsgvygyhhack",
    "hamlhandlebarshaskellhaxehbshclhhhjsonhlslhpphrlhshtaccesshtmhtmlhtml-derivativehttphurlh",
    "xhxmlhxxhyimbainij2jadejavajavascriptjinjajinja2jljsjsonjson5jsoncjsonljsonnetjsxjuliajus",
    "tjustfilekdlkotlinkqlktktskustolatexleanlean4lesslibsonnetliquidlisplitllvmloglprlsplualu",
    "aummakemakefilemarkdownmarkomathematicamatlabmbtmbtimdmdcmdxmediawikimermaidmipsmipsasmmj",
    "smkmlmlimmmmdmojomoonbitmovemtsmustachenextflownextflow-groovynfnginxnimnixnshnsinsisnunu",
    "shellobjcobjcppobject-pascalobjective-cobjective-cppobjectivecobjectpascalocamloctaveodin",
    "openscadorgpaspascalpatchperlperl6phppklplplainplaintextplsqlpmpopostcsspotpotxpowerquery",
    "powershellpppqprismaprologpromqlpropertiesprotoprotobufpsps1psd1psm1pugpuppetpurescriptpw",
    "shpypythonqlqmlqmldirqssrracketrakurazorrbrbsregregexregexprestructuredtextriscvrktrocqro",
    "nrosmsgrsrscriptrstrubyruby-signaturerustssassasssbtscscadscalaschemescmscsssdblshshaders",
    "haderlabshellshellscriptshellsessionsmalltalksmithysolsoliditysparqlsplsplunksqlssh-confi",
    "gststatastylstylussurqlsurrealqlsvsveltesvgsvhswiftsystem-verilogsystemdsystemverilogtalo",
    "ntalonscripttcltemplterraformtextexttftfvarstomltreststs-tagstscntsptsrxtsvtsxttlturtletw",
    "igtxttyptypescripttypespectypstvvalavbvbavbnetvbscriptverilogvertvhdvhdlvimvimlvimscriptv",
    "uevue-htmlvue-vinevyvyperwasmwatwgslwikiwikitextwitwlwolframxmlxsdxslxsltyamlymlzenscript",
    "zigzonzszsh",
);

const ALIAS_OFFS: [u16; ALIAS_COUNT + 1] = [
    0, 2, 10, 14, 26, 40, 43, 46, 50, 53, 56, 60, 64, 76, 86, 92, 102, 106, 109, 120, 123, 126,
    134, 137, 145, 150, 160, 163, 166, 175, 179, 182, 187, 196, 198, 207, 212, 215, 221, 226, 230,
    235, 240, 243, 244, 246, 249, 251, 258, 263, 266, 268, 271, 277, 281, 284, 286, 293, 296, 300,
    304, 311, 316, 319, 322, 327, 337, 343, 349, 361, 372, 376, 383, 396, 399, 402, 405, 412, 414,
    420, 426, 429, 432, 435, 437, 445, 449, 452, 455, 458, 464, 465, 469, 472, 478, 485, 489, 491,
    497, 507, 510, 516, 519, 522, 533, 537, 540, 542, 547, 553, 556, 566, 569, 572, 575, 581, 583,
    586, 587, 589, 592, 595, 598, 601, 604, 607, 614, 620, 624, 630, 633, 640, 658, 675, 679, 681,
    687, 690, 693, 696, 698, 708, 716, 724, 735, 740, 744, 751, 761, 771, 774, 779, 789, 799, 803,
    805, 812, 814, 828, 840, 846, 848, 851, 857, 864, 870, 874, 877, 880, 883, 885, 886, 890, 894,
    904, 911, 915, 918, 921, 923, 928, 932, 935, 938, 940, 948, 951, 955, 970, 974, 978, 980, 984,
    987, 989, 993, 996, 998, 1002, 1006, 1016, 1021, 1027, 1029, 1031, 1035, 1040, 1045, 1050,
    1057, 1060, 1065, 1069, 1077, 1080, 1086, 1089, 1091, 1094, 1099, 1104, 1108, 1113, 1117,
    1126, 1132, 1136, 1139, 1143, 1146, 1149, 1152, 1155, 1159, 1160, 1164, 1172, 1180, 1185,
    1196, 1202, 1205, 1209, 1211, 1214, 1217, 1226, 1233, 1237, 1244, 1247, 1249, 1251, 1254,
    1256, 1259, 1263, 1270, 1274, 1277, 1285, 1293, 1308, 1310, 1315, 1318, 1321, 1324, 1327,
    1331, 1333, 1340, 1344, 1350, 1363, 1374, 1387, 1397, 1409, 1414, 1420, 1424, 1432, 1435,
    1438, 1444, 1449, 1453, 1458, 1461, 1464, 1466, 1471, 1480, 1485, 1487, 1489, 1496, 1499,
    1503, 1513, 1523, 1525, 1527, 1533, 1539, 1545, 1555, 1560, 1568, 1570, 1573, 1577, 1581,
    1584, 1590, 1600, 1604, 1606, 1612, 1614, 1617, 1623, 1626, 1627, 1633, 1637, 1642, 1644,
    1647, 1650, 1655, 1661, 1677, 1682, 1685, 1689, 1692, 1698, 1700, 1707, 1710, 1714, 1728,
    1732, 1733, 1736, 1740, 1743, 1745, 1749, 1754, 1760, 1763, 1767, 1771, 1773, 1779, 1788,
    1793, 1804, 1816, 1825, 1831, 1834, 1842, 1848, 1851, 1857, 1860, 1870, 1872, 1877, 1881,
    1887, 1892, 1901, 1903, 1909, 1912, 1915, 1920, 1934, 1941, 1954, 1959, 1970, 1973, 1978,
    1987, 1990, 1994, 1996, 2002, 2006, 2010, 2012, 2019, 2023, 2026, 2030, 2033, 2036, 2039,
    2045, 2049, 2052, 2055, 2065, 2073, 2078, 2079, 2083, 2085, 2088, 2093, 2101, 2108, 2112,
    2115, 2119, 2122, 2126, 2135, 2138, 2146, 2154, 2156, 2161, 2165, 2168, 2172, 2176, 2184,
    2187, 2189, 2196, 2199, 2202, 2205, 2209, 2213, 2216, 2225, 2228, 2231, 2233, 2236,
];

// Keep the `ALIAS_OFFS` literal as `const` for `const fn name_bytes_eq`, `ALIAS_PACKED`, and
// `web.test.mjs` (unreferenced at runtime); emit one `static` block-16 checkpoint + `u8` index.
const ALIAS_PACKED: PackedIndex<ALIAS_COUNT, ALIAS_BLOCK_COUNT> =
    pack_pool_index(ALIAS_POOL.as_bytes(), &ALIAS_OFFS);
const MAX_ALIAS_LEN: usize = ALIAS_PACKED.max_len;
static ALIAS_BLOCK_OFFS: [u16; ALIAS_BLOCK_COUNT] = ALIAS_PACKED.block_offs;
static ALIAS_LENS: [u8; ALIAS_COUNT] = ALIAS_PACKED.lens;

static ALIAS_IDS: [u8; ALIAS_COUNT] = [
    20, 150, 1, 174, 174, 2, 2, 9, 2, 3, 3, 3, 4, 174, 5, 5, 6, 7, 8, 70, 174, 9, 10, 10, 11, 3,
    12, 13, 13, 152, 14, 14, 14, 16, 15, 16, 17, 17, 18, 111, 111, 19, 20, 21, 35, 34, 22, 23, 24,
    28, 34, 23, 25, 25, 83, 32, 32, 26, 26, 26, 26, 27, 14, 28, 28, 29, 30, 31, 31, 32, 64, 152,
    45, 33, 34, 40, 144, 35, 35, 139, 36, 37, 174, 38, 60, 38, 39, 38, 34, 40, 41, 42, 43, 121,
    81, 44, 47, 45, 45, 14, 46, 121, 121, 47, 19, 26, 32, 32, 48, 49, 32, 46, 50, 51, 51, 48, 48,
    54, 56, 55, 55, 55, 54, 55, 55, 60, 26, 52, 53, 54, 55, 54, 55, 64, 56, 56, 56, 56, 53, 58,
    57, 58, 59, 59, 35, 64, 60, 44, 44, 62, 61, 62, 63, 64, 167, 65, 66, 57, 59, 66, 65, 67, 69,
    67, 69, 68, 69, 63, 69, 69, 21, 70, 71, 72, 73, 74, 72, 167, 34, 75, 76, 34, 51, 73, 5, 77,
    77, 77, 78, 79, 74, 152, 34, 26, 80, 81, 84, 133, 82, 83, 84, 84, 90, 83, 85, 86, 85, 87, 88,
    89, 90, 91, 91, 92, 93, 94, 93, 93, 94, 95, 96, 96, 97, 88, 98, 32, 174, 99, 100, 121, 32,
    101, 102, 116, 103, 103, 104, 105, 186, 106, 109, 109, 104, 104, 107, 184, 108, 10, 10, 83,
    103, 117, 117, 116, 108, 135, 109, 110, 174, 72, 69, 69, 69, 111, 112, 113, 114, 114, 114,
    115, 115, 116, 116, 121, 116, 116, 116, 121, 117, 106, 118, 119, 120, 121, 121, 44, 122, 138,
    123, 124, 122, 0, 0, 125, 122, 126, 36, 126, 126, 127, 128, 121, 127, 129, 130, 131, 81, 132,
    132, 128, 128, 128, 128, 133, 134, 73, 128, 135, 135, 30, 136, 5, 36, 137, 32, 138, 139, 144,
    144, 140, 141, 141, 143, 10, 32, 33, 145, 142, 145, 137, 143, 144, 144, 145, 10, 146, 147,
    148, 148, 119, 148, 32, 32, 149, 150, 152, 151, 151, 152, 152, 152, 153, 154, 155, 155, 156,
    157, 157, 158, 5, 153, 159, 160, 160, 161, 161, 178, 162, 187, 178, 163, 178, 81, 178, 164,
    164, 165, 166, 167, 95, 0, 167, 167, 168, 57, 174, 174, 57, 174, 169, 170, 171, 172, 172, 173,
    0, 175, 174, 174, 175, 176, 35, 177, 177, 177, 177, 178, 64, 179, 179, 180, 180, 180, 181,
    181, 174, 135, 135, 182, 182, 183, 184, 184, 185, 186, 186, 187, 187, 187, 187, 188, 188, 189,
    190, 190, 189, 152,
];

/// Each lexer's canonical name, by id, indexed into `ALIAS_POOL` / `ALIAS_OFFS`.
const NAME_ALIAS_IDX: [u16; NAME_COUNT] = [
    291, 2, 5, 9, 12, 14, 16, 17, 18, 21, 22, 24, 26, 28, 30, 34, 35, 37, 38, 41, 42, 43, 46, 47,
    48, 52, 60, 61, 64, 65, 66, 67, 69, 73, 74, 78, 80, 81, 85, 86, 89, 90, 91, 92, 95, 97, 100,
    103, 108, 109, 112, 114, 127, 128, 131, 132, 135, 140, 141, 142, 146, 150, 151, 152, 153, 155,
    156, 163, 165, 164, 171, 172, 173, 174, 175, 179, 180, 186, 188, 189, 194, 195, 198, 199, 200,
    204, 205, 207, 208, 209, 210, 211, 213, 214, 218, 219, 220, 222, 224, 227, 228, 231, 232, 234,
    236, 237, 239, 244, 246, 256, 257, 263, 264, 265, 268, 270, 274, 278, 280, 281, 282, 284, 286,
    288, 289, 293, 295, 299, 300, 303, 304, 305, 307, 313, 314, 318, 320, 323, 325, 326, 329, 331,
    337, 340, 341, 343, 345, 346, 350, 353, 354, 357, 359, 361, 362, 364, 365, 367, 368, 371, 373,
    375, 377, 380, 385, 386, 387, 388, 393, 399, 400, 401, 403, 404, 407, 409, 410, 412, 416, 419,
    421, 423, 428, 430, 432, 433, 435, 436, 440, 442, 443,
];

static NAME_ALIAS_IDX_TABLE: [u16; NAME_COUNT] = NAME_ALIAS_IDX;

/// Each token type's Zed capture name, by id, packed.
const TOKEN_POOL: &str = concat!(
    "noneattributeattribute.jsxbooleancommentcomment.docconstantconstant.builtinconstructordif",
    "f.minusdiff.plusembeddedemphasisemphasis.strongfunctionfunction.definitionfunction.method",
    "keywordkeyword.controlkeyword.declarationkeyword.importkeyword.operatorlabelnamespacenumb",
    "eroperatorpredictivepreprocprimarypropertyproperty.json_keypunctuationpunctuation.bracket",
    "punctuation.bracket.htmlpunctuation.bracket.jsxpunctuation.delimiterpunctuation.delimiter",
    ".htmlpunctuation.delimiter.jsxpunctuation.list_markerpunctuation.markuppunctuation.specia",
    "lselectorselector.classselector.idstringstring.escapestring.regexstring.specialstring.spe",
    "cial.symboltagtag.doctypetag.jsxtext.jsxtext.literaltitletypetype.builtintype.classvariab",
    "levariable.parametervariable.specialemphasis.strong.italicenumhintkeyword.jsdoclink_textl",
    "ink_urimarkup.strikethroughselector.pseudotag.component.jsxtype.jsdocvariable.jsdocvarian",
    "tbackgroundforeground",
);

const TOKEN_OFFS: [u16; TOKEN_COUNT + 1] = [
    0, 4, 13, 26, 33, 40, 51, 59, 75, 86, 96, 105, 113, 121, 136, 144, 163, 178, 185, 200, 219,
    233, 249, 254, 263, 269, 277, 287, 294, 301, 309, 326, 337, 356, 380, 403, 424, 450, 475, 498,
    516, 535, 543, 557, 568, 574, 587, 599, 613, 634, 637, 648, 655, 663, 675, 680, 684, 696, 706,
    714, 732, 748, 770, 774, 778, 791, 800, 808, 828, 843, 860, 870, 884, 891, 901, 911,
];

// Keep `TOKEN_OFFS` as `const` for `const fn token_bytes_eq` and `TOKEN_PACKED` (unreferenced at
// runtime); emit one `static` block-16 checkpoint + `u8` length index.
const TOKEN_PACKED: PackedIndex<TOKEN_COUNT, TOKEN_BLOCK_COUNT> =
    pack_pool_index(TOKEN_POOL.as_bytes(), &TOKEN_OFFS);
const MAX_TOKEN_LEN: usize = TOKEN_PACKED.max_len;
static TOKEN_BLOCK_OFFS: [u16; TOKEN_BLOCK_COUNT] = TOKEN_PACKED.block_offs;
static TOKEN_LENS: [u8; TOKEN_COUNT] = TOKEN_PACKED.lens;

#[cfg(test)]
mod tests {
    use super::{
        ALIAS_COUNT, ALIAS_IDS, ALIAS_OFFS, ALIAS_POOL, NAME_ALIAS_IDX, NAME_COUNT, TOKEN_COUNT,
        TOKEN_OFFS, TOKEN_POOL, alias_name, aliases, lookup_alias_ignore_ascii_case, lookup_token,
        name, name_bytes_eq, token, token_bytes_eq,
    };

    fn assert_pool_offsets(label: &str, pool: &str, offs: &[u16]) {
        assert_eq!(offs[0], 0, "{label} must start at 0");
        assert_eq!(usize::from(offs[offs.len() - 1]), pool.len(), "{label} must end at pool len");
        for (i, pair) in offs.windows(2).enumerate() {
            let a = usize::from(pair[0]);
            let b = usize::from(pair[1]);
            assert!(a < b, "{label} non-increasing offset at {i}: {a} >= {b}");
            assert!(pool.is_char_boundary(a), "{label} offset {a} not on UTF-8 boundary");
            assert!(pool.is_char_boundary(b), "{label} offset {b} not on UTF-8 boundary");
        }
    }

    #[test]
    fn packed_lang_and_token_tables_round_trip() {
        assert_eq!(ALIAS_OFFS.len(), ALIAS_COUNT + 1);
        assert_eq!(ALIAS_IDS.len(), ALIAS_COUNT);
        assert_eq!(NAME_ALIAS_IDX.len(), NAME_COUNT);
        assert_eq!(TOKEN_OFFS.len(), TOKEN_COUNT + 1);
        assert!(ALIAS_POOL.is_ascii());
        assert!(TOKEN_POOL.is_ascii());
        assert_pool_offsets("ALIAS_POOL", ALIAS_POOL, &ALIAS_OFFS);
        assert_pool_offsets("TOKEN_POOL", TOKEN_POOL, &TOKEN_OFFS);

        for i in 0..ALIAS_COUNT {
            let key = alias_name(i);
            let id = ALIAS_IDS[i];
            assert!(usize::from(id) < NAME_COUNT, "alias {key:?} id {id} out of range");
            assert!(
                key.bytes().all(|b| !b.is_ascii_uppercase()),
                "alias {key:?} must be lowercase"
            );
            if i > 0 {
                assert!(alias_name(i - 1) < key, "ALIAS_POOL out of order at {i}");
            }
            assert_eq!(lookup_alias_ignore_ascii_case(key), Some(id), "{key:?}");
            assert_eq!(
                lookup_alias_ignore_ascii_case(&key.to_ascii_uppercase()),
                Some(id),
                "upper {key:?}"
            );
        }
        assert_eq!(aliases().count(), ALIAS_COUNT);
        assert_eq!(lookup_alias_ignore_ascii_case(""), None);
        assert_eq!(lookup_alias_ignore_ascii_case("zzzzzz"), None);

        for id in 0..NAME_COUNT {
            let alias_idx = usize::from(NAME_ALIAS_IDX[id]);
            assert!(alias_idx < ALIAS_COUNT, "name alias idx out of range for id {id}");
            assert_eq!(usize::from(ALIAS_IDS[alias_idx]), id, "name id mismatch for {id}");
            let canonical = name(id);
            assert_eq!(canonical, alias_name(alias_idx));
            assert!(name_bytes_eq(id as u8, canonical.as_bytes()));
            assert!(!name_bytes_eq(id as u8, b""));
        }
        assert_eq!(lookup_alias_ignore_ascii_case("rust"), Some(145));
        assert_eq!(name(0), "plain");
        assert_eq!(name(145), "rust");
        assert_eq!(name(NAME_COUNT - 1), "zig");

        for id in 0..TOKEN_COUNT {
            let tok = token(id);
            assert_eq!(lookup_token(tok), Some(id as u8), "token {tok:?}");
            assert!(token_bytes_eq(id as u8, tok.as_bytes()));
            assert!(!token_bytes_eq(id as u8, b""));
        }
        assert_eq!(token(0), "none");
        assert_eq!(token(TOKEN_COUNT - 1), "foreground");
        assert_eq!(lookup_token("no.such.token"), None);
    }
}

#[cfg(test)]
#[path = "langs_fast_tests.rs"]
mod langs_fast_tests;
