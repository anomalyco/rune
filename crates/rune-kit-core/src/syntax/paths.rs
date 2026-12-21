//! The language Desktop's diffs and file views colour a file as, from its name.

use core::cmp::Ordering;

/// The Highlights language name for the file at `path` (`/` or `\` separated): the whole file
/// name (`Makefile`, `CMakeLists.txt`), else a two-part extension (`component.ts`), else the
/// extension, matched case-insensitively against Desktop's path table and Highlights' dedicated
/// language aliases (`.svg`, `.xsd`, `.cu`, `.c3`, `.zon`, `.gradle`, `.sbt`, `.edn`, ...),
/// falling back to `"auto"` (`Lang::AUTO`) for unrecognized code-like file extensions (`.blood`,
/// `.capnp`, `.purs`, `.jison`, `.soy`, ...).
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
    binary_search_range(0, PATH_COUNT, |i| path_key(i).cmp(name))
        .or_else(|| {
            (PATH_UPPER_START..PATH_UPPER_END).find(|&i| {
                let k = path_key(i);
                k.len() > 1 && k.eq_ignore_ascii_case(name)
            })
        })
        .map(path_val)
}

fn lookup_lower(key: &str) -> Option<&'static str> {
    let lower = || key.bytes().map(|b| b.to_ascii_lowercase());
    binary_search_range(0, PATH_COUNT, |i| path_key(i).bytes().cmp(lower())).map(path_val)
}

fn dedicated_lang_for_ext(ext: &str) -> Option<&'static str> {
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
    let lower = || ext.bytes().map(|b| b.to_ascii_lowercase());
    binary_search_range(0, NON_CODE_COUNT, |i| non_code_ext(i).bytes().cmp(lower())).is_none()
}

#[inline]
fn path_key(idx: usize) -> &'static str {
    let start = usize::from(PATH_KEY_OFFS[idx]);
    let end = usize::from(PATH_KEY_OFFS[idx + 1]);
    &PATH_KEYS_POOL[start..end]
}

#[inline]
fn path_val(idx: usize) -> &'static str {
    let val_id = usize::from(PATH_VAL_IDS[idx]);
    let start = usize::from(PATH_VAL_OFFS[val_id]);
    let end = usize::from(PATH_VAL_OFFS[val_id + 1]);
    &PATH_VALS_POOL[start..end]
}

#[inline]
fn non_code_ext(idx: usize) -> &'static str {
    let start = usize::from(NON_CODE_OFFS[idx]);
    let end = usize::from(NON_CODE_OFFS[idx + 1]);
    &NON_CODE_POOL[start..end]
}

fn binary_search_range(
    mut lo: usize,
    mut hi: usize,
    mut cmp: impl FnMut(usize) -> Ordering,
) -> Option<usize> {
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        match cmp(mid) {
            Ordering::Less => lo = mid + 1,
            Ordering::Greater => hi = mid,
            Ordering::Equal => return Some(mid),
        }
    }
    None
}

const PATH_COUNT: usize = 357;
const PATH_UPPER_START: usize = 1;
const PATH_UPPER_END: usize = 23;
const PATH_VAL_COUNT: usize = 166;
const NON_CODE_COUNT: usize = 187;

const _: () = {
    assert!(PATH_KEYS_POOL.len() <= u16::MAX as usize);
    assert!(PATH_VALS_POOL.len() <= u16::MAX as usize);
    assert!(NON_CODE_POOL.len() <= u16::MAX as usize);
    assert!(PATH_VAL_COUNT <= u8::MAX as usize + 1);
};

/// File names and extensions Desktop's diffs and file views name a language by (Pierre's
/// `getFiletypeFromFileName`, `@pierre/diffs` 1.6.1), strictly sorted and packed into a flat UTF-8
/// pool; value ID `0` is `""` where Highlights has no lexer, so the file draws plain.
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

static PATH_KEY_OFFS: [u16; PATH_COUNT + 1] = [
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

/// Deduplicated sorted language names referenced by `PATH_VAL_IDS`; ID `0` is `""`.
const PATH_VALS_POOL: &str = concat!(
    "abapadaangular-htmlangular-tsaplapplescriptasmastroawkballerinabeancountberrybicepbladebs",
    "lccadencecairoclojurecmakecmdcobolcodeqlcoffeecommon-lispcppcsharpcsscuecypherddartdaxdif",
    "fdockerfiledream-makerelixirelmemacs-lisperberlangf03f08f77fishfluentfortran-fixed-formfo",
    "rtran-free-formfsharpgdresourcegdscriptgdshadergit-commitgit-rebasegleamglimmer-jsglimmer",
    "-tsglslgnuplotgographqlgroovyhackhamlhandlebarshaskellhaxehclhjsonhlslhtmlimbajavajavascr",
    "iptjinjajsonjson5jsoncjsonljsonnetjsxjuliakotlinktskustoleanlessliquidlispllvmlualuaumake",
    "filemarkdownmarkomatlabmdxmermaidmovenimnixnushellobjective-cppocamlodinpascalperlphppowe",
    "rquerypowershellprismaprotobufpugpythonqmlrrakurazorregexprubyrustsassassscalaschemescsss",
    "dblshaderlabshellscriptsmalltalksoliditysparqlsplunksqlstylussvelteswifttalonscripttcltem",
    "pltextftfvarstomltsxturtletwigtypescripttypstvvbverilogvhdlvimlvuewasmwgslwitwolframxmlya",
    "mlymlzenscriptzigzsh",
);

static PATH_VAL_OFFS: [u16; PATH_VAL_COUNT + 1] = [
    0, 0, 4, 7, 19, 29, 32, 43, 46, 51, 54, 63, 72, 77, 82, 87, 90, 91, 98, 103, 110, 115, 118,
    123, 129, 135, 146, 149, 155, 158, 161, 167, 168, 172, 175, 179, 189, 200, 206, 209, 219, 222,
    228, 231, 234, 237, 241, 247, 265, 282, 288, 298, 306, 314, 324, 334, 339, 349, 359, 363, 370,
    372, 379, 385, 389, 393, 403, 410, 414, 417, 422, 426, 430, 434, 438, 448, 453, 457, 462, 467,
    472, 479, 482, 487, 493, 496, 501, 505, 509, 515, 519, 523, 526, 530, 538, 546, 551, 557, 560,
    567, 571, 574, 577, 584, 597, 602, 606, 612, 616, 619, 629, 639, 645, 653, 656, 662, 665, 666,
    670, 675, 681, 685, 689, 692, 696, 701, 707, 711, 715, 724, 735, 744, 752, 758, 764, 767, 773,
    779, 784, 795, 798, 803, 806, 808, 814, 818, 821, 827, 831, 841, 846, 847, 849, 856, 860, 864,
    867, 871, 875, 878, 885, 888, 892, 895, 904, 907, 910,
];

static PATH_VAL_IDS: [u8; PATH_COUNT] = [
    15, 120, 114, 114, 120, 120, 20, 0, 53, 120, 120, 35, 120, 120, 93, 0, 114, 116, 120, 120,
    114, 120, 114, 1, 2, 2, 0, 0, 2, 5, 6, 63, 120, 0, 0, 7, 8, 9, 10, 0, 165, 21, 114, 12, 11, 0,
    13, 14, 15, 120, 114, 114, 114, 16, 18, 22, 26, 17, 0, 74, 89, 25, 19, 19, 19, 141, 20, 21,
    22, 22, 24, 3, 4, 0, 0, 26, 30, 120, 27, 118, 28, 0, 148, 29, 26, 0, 30, 31, 32, 33, 0, 0, 34,
    36, 0, 35, 0, 14, 39, 38, 0, 40, 41, 37, 37, 47, 42, 43, 48, 44, 48, 48, 0, 45, 19, 47, 58,
    49, 49, 49, 46, 70, 51, 52, 120, 54, 56, 55, 58, 59, 60, 59, 61, 61, 62, 0, 57, 62, 103, 63,
    64, 65, 65, 68, 26, 69, 70, 26, 41, 66, 0, 71, 71, 0, 67, 129, 19, 72, 0, 75, 113, 73, 120,
    75, 75, 0, 82, 74, 76, 77, 78, 79, 80, 0, 81, 85, 83, 84, 86, 87, 66, 80, 88, 89, 148, 90, 0,
    0, 89, 141, 91, 92, 0, 93, 94, 95, 96, 94, 0, 97, 0, 98, 7, 74, 93, 104, 104, 104, 104, 103,
    98, 114, 99, 148, 0, 0, 62, 100, 100, 100, 101, 102, 105, 106, 117, 106, 34, 28, 108, 108, 0,
    117, 0, 0, 107, 0, 120, 0, 0, 0, 0, 109, 0, 111, 0, 0, 112, 110, 110, 110, 113, 0, 114, 114,
    114, 23, 115, 0, 28, 116, 120, 120, 117, 118, 120, 120, 0, 119, 0, 50, 0, 25, 25, 132, 121, 0,
    120, 0, 122, 123, 124, 124, 125, 6, 126, 127, 0, 165, 128, 0, 114, 125, 0, 131, 0, 132, 133,
    134, 125, 130, 114, 141, 135, 135, 152, 136, 152, 137, 107, 138, 0, 139, 140, 141, 142, 143,
    0, 144, 50, 0, 148, 148, 0, 145, 146, 147, 149, 150, 27, 0, 151, 151, 58, 0, 153, 153, 154,
    148, 155, 0, 114, 156, 156, 157, 0, 158, 159, 0, 160, 160, 160, 161, 162, 164, 163, 165, 114,
];

#[cfg(all(test, feature = "syntax"))]
pub(super) fn non_code_extensions() -> &'static [&'static str] {
    static CACHE: std::sync::OnceLock<Vec<&'static str>> = std::sync::OnceLock::new();
    CACHE.get_or_init(|| (0..NON_CODE_COUNT).map(non_code_ext).collect()).as_slice()
}

const NON_CODE_POOL: &str = concat!(
    "7zaaacadocaiapkarrowascasciidocaviavifavrobakbibbinbmpbz2cercfgchangelogcitationclassconf",
    "configcopyingcrtcsvdatdbdebderdesktopdevicedistdlldmgdocdockerignoredocxds_storedtadylibe",
    "ditorconfigemlenveotepsepuberreslintignoreexampleexefeatherfeatureflacgifgitattributesgit",
    "ignoregitkeepgitmodulesgpggzhtaccesshttpicnsicoignoreiniipaisojarjpegjpgkeyliblicenseloca",
    "llocklockbloglogslz4m4am4vmailmapmanmboxmdcmediawikimkvmovmp3mp4msinewsnoticenpmignoreoob",
    "joggoldopusorcorgorigotfoutp12parquetpatentspathpdfpempfxpkgplainplistpngpopodpotpotxpptp",
    "ptxprettierignorepropertiespspsdpsvpubpycpydpyoqmldirrarreadmeregrejrestrlibrmetarpmrstrt",
    "fsampleservicesha256sha512sigsnapsosocketsqlitesqlite3srtssvsumswoswptartargettemptexitex",
    "ttgztiftifftimertmptodotsvttftxtvttwarwavwebmwebpwhlwikiwoffwoff2xlsxlsxxzzipzst",
);

static NON_CODE_OFFS: [u16; NON_CODE_COUNT + 1] = [
    0, 2, 3, 6, 10, 12, 15, 20, 23, 31, 34, 38, 42, 45, 48, 51, 54, 57, 60, 63, 72, 80, 85, 89,
    95, 102, 105, 108, 111, 113, 116, 119, 126, 132, 136, 139, 142, 145, 157, 161, 169, 172, 177,
    189, 192, 195, 198, 201, 205, 208, 220, 227, 230, 237, 244, 248, 251, 264, 273, 280, 290, 293,
    295, 303, 307, 311, 314, 320, 323, 326, 329, 332, 336, 339, 342, 345, 352, 357, 361, 366, 369,
    373, 376, 379, 382, 389, 392, 396, 399, 408, 411, 414, 417, 420, 423, 427, 433, 442, 443, 446,
    449, 452, 456, 459, 462, 466, 469, 472, 475, 482, 489, 493, 496, 499, 502, 505, 510, 515, 518,
    520, 523, 526, 530, 533, 537, 551, 561, 563, 566, 569, 572, 575, 578, 581, 587, 590, 596, 599,
    602, 606, 610, 615, 618, 621, 624, 630, 637, 643, 649, 652, 656, 658, 664, 670, 677, 680, 683,
    686, 689, 692, 695, 701, 705, 709, 713, 716, 719, 723, 728, 731, 735, 738, 741, 744, 747, 750,
    753, 757, 761, 764, 768, 772, 777, 780, 784, 786, 789, 792,
];

#[cfg(test)]
mod tests {
    use super::{
        NON_CODE_COUNT, NON_CODE_OFFS, NON_CODE_POOL, PATH_COUNT, PATH_KEY_OFFS, PATH_KEYS_POOL,
        PATH_UPPER_END, PATH_UPPER_START, PATH_VAL_COUNT, PATH_VAL_IDS, PATH_VAL_OFFS,
        PATH_VALS_POOL, is_code_extension, lang_for_path, lookup_lower, lookup_name, non_code_ext,
        path_key, path_val,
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

    #[test]
    fn packed_path_tables_invariants_and_round_trip() {
        assert_eq!(PATH_KEY_OFFS.len(), PATH_COUNT + 1);
        assert_eq!(PATH_VAL_OFFS.len(), PATH_VAL_COUNT + 1);
        assert_eq!(PATH_VAL_IDS.len(), PATH_COUNT);
        assert_eq!(NON_CODE_OFFS.len(), NON_CODE_COUNT + 1);

        assert_pool_offsets("PATH_KEYS_POOL", PATH_KEYS_POOL, &PATH_KEY_OFFS, true);
        assert_pool_offsets("PATH_VALS_POOL", PATH_VALS_POOL, &PATH_VAL_OFFS, false);
        assert_pool_offsets("NON_CODE_POOL", NON_CODE_POOL, &NON_CODE_OFFS, true);

        // Value ID 0 is the empty plain-text sentinel; all remaining unique values are non-empty.
        assert_eq!(PATH_VAL_OFFS[1], 0);
        for i in 1..PATH_VAL_COUNT {
            let prev =
                &PATH_VALS_POOL[usize::from(PATH_VAL_OFFS[i - 1])..usize::from(PATH_VAL_OFFS[i])];
            let curr =
                &PATH_VALS_POOL[usize::from(PATH_VAL_OFFS[i])..usize::from(PATH_VAL_OFFS[i + 1])];
            assert!(!curr.is_empty(), "empty value at non-zero id {i}");
            assert!(prev < curr, "PATH_VALS_POOL out of order at {i}: {prev:?} >= {curr:?}");
        }

        for i in 0..PATH_COUNT {
            assert!(usize::from(PATH_VAL_IDS[i]) < PATH_VAL_COUNT, "val id out of range at {i}");
            let k = path_key(i);
            let v = path_val(i);
            if i > 0 {
                assert!(path_key(i - 1) < k, "PATH_KEYS_POOL out of order at {i}");
            }
            let has_upper = k.bytes().any(|b| b.is_ascii_uppercase());
            let in_upper_range = (PATH_UPPER_START..PATH_UPPER_END).contains(&i);
            assert_eq!(has_upper, in_upper_range, "uppercase range mismatch at {i}: {k:?}");
            assert_eq!(lookup_name(k), Some(v), "lookup_name mismatch for {k:?}");
            if !has_upper {
                assert_eq!(lookup_lower(k), Some(v), "lookup_lower mismatch for {k:?}");
                assert_eq!(
                    lookup_lower(&k.to_ascii_uppercase()),
                    Some(v),
                    "lookup_lower upper mismatch for {k:?}"
                );
            }
        }

        // Capitalized filenames match case-insensitively when len > 1; single-letter P/R do not.
        assert_eq!(path_key(PATH_UPPER_START), "Appraisals");
        assert_eq!(path_key(PATH_UPPER_END - 1), "WORKSPACE");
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
        assert_eq!(lookup_name(""), None);
        assert_eq!(lookup_name("zzzzzz"), None);

        for i in 0..NON_CODE_COUNT {
            let ext = non_code_ext(i);
            if i > 0 {
                assert!(non_code_ext(i - 1) < ext, "NON_CODE_POOL out of order at {i}");
            }
            assert!(!is_code_extension(ext), "expected non-code ext {ext:?}");
            assert!(
                !is_code_extension(&ext.to_ascii_uppercase()),
                "expected non-code upper {ext:?}"
            );
        }
        assert!(is_code_extension("rs"));
        assert!(!is_code_extension(""));
        assert!(!is_code_extension("123"));
        assert!(!is_code_extension("rs~"));

        #[cfg(feature = "syntax")]
        {
            let list = super::non_code_extensions();
            assert_eq!(list.len(), NON_CODE_COUNT);
            for (i, &ext) in list.iter().enumerate() {
                assert_eq!(ext, non_code_ext(i));
            }
        }
    }
}
