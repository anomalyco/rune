#!/usr/bin/env python3
"""Generate deterministic Unicode property, normalization, and line-break tables
for `crates/rune-unicode/src/tables/` from a Unicode Character Database (UCD)
directory.

Usage:
    python3 tools/gen-unicode-tables.py --ucd-dir /path/to/ucd
    python3 tools/gen-unicode-tables.py --ucd-dir /path/to/ucd --verify

Zero third-party Python dependencies (Python 3.11+ stdlib only).
"""

from __future__ import annotations

import argparse
import re
import sys
from pathlib import Path

NUM_CP = 0x110000
BLOCK_SIZE = 16
SUPP_START = 0x10000
SUPP_END = 0x40000
PAGE_SIZE = 512
BLOCKS_PER_PAGE = PAGE_SIZE // BLOCK_SIZE
PLANE14_START = 0xE0000
PLANE14_END = 0xE0200
CJK_BMP_START = 0xF900
CJK_BMP_END = 0xFAD9
CJK_SUPP_START = 0x2F800
CJK_SUPP_END = 0x2FA1D

# (discriminant, RustVariant, iso15924, ucd_long_name)
SCRIPTS = [
    (0, "Common", "Zyyy", "Common"),
    (1, "Inherited", "Zinh", "Inherited"),
    (2, "Arabic", "Arab", "Arabic"),
    (3, "Armenian", "Armn", "Armenian"),
    (4, "Bengali", "Beng", "Bengali"),
    (5, "Bopomofo", "Bopo", "Bopomofo"),
    (6, "Cherokee", "Cher", "Cherokee"),
    (7, "Coptic", "Copt", "Coptic"),
    (8, "Cyrillic", "Cyrl", "Cyrillic"),
    (9, "Deseret", "Dsrt", "Deseret"),
    (10, "Devanagari", "Deva", "Devanagari"),
    (11, "Ethiopic", "Ethi", "Ethiopic"),
    (12, "Georgian", "Geor", "Georgian"),
    (13, "Gothic", "Goth", "Gothic"),
    (14, "Greek", "Grek", "Greek"),
    (15, "Gujarati", "Gujr", "Gujarati"),
    (16, "Gurmukhi", "Guru", "Gurmukhi"),
    (17, "Han", "Hani", "Han"),
    (18, "Hangul", "Hang", "Hangul"),
    (19, "Hebrew", "Hebr", "Hebrew"),
    (20, "Hiragana", "Hira", "Hiragana"),
    (21, "Kannada", "Knda", "Kannada"),
    (22, "Katakana", "Kana", "Katakana"),
    (23, "Khmer", "Khmr", "Khmer"),
    (24, "Lao", "Laoo", "Lao"),
    (25, "Latin", "Latn", "Latin"),
    (26, "Malayalam", "Mlym", "Malayalam"),
    (27, "Mongolian", "Mong", "Mongolian"),
    (28, "Myanmar", "Mymr", "Myanmar"),
    (29, "Ogham", "Ogam", "Ogham"),
    (30, "OldItalic", "Ital", "Old_Italic"),
    (31, "Oriya", "Orya", "Oriya"),
    (32, "Runic", "Runr", "Runic"),
    (33, "Sinhala", "Sinh", "Sinhala"),
    (34, "Syriac", "Syrc", "Syriac"),
    (35, "Tamil", "Taml", "Tamil"),
    (36, "Telugu", "Telu", "Telugu"),
    (37, "Thaana", "Thaa", "Thaana"),
    (38, "Thai", "Thai", "Thai"),
    (39, "Tibetan", "Tibt", "Tibetan"),
    (40, "CanadianAboriginal", "Cans", "Canadian_Aboriginal"),
    (41, "Yi", "Yiii", "Yi"),
    (42, "Tagalog", "Tglg", "Tagalog"),
    (43, "Hanunoo", "Hano", "Hanunoo"),
    (44, "Buhid", "Buhd", "Buhid"),
    (45, "Tagbanwa", "Tagb", "Tagbanwa"),
    (46, "Braille", "Brai", "Braille"),
    (47, "Cypriot", "Cprt", "Cypriot"),
    (48, "Limbu", "Limb", "Limbu"),
    (49, "LinearB", "Linb", "Linear_B"),
    (50, "Osmanya", "Osma", "Osmanya"),
    (51, "Shavian", "Shaw", "Shavian"),
    (52, "TaiLe", "Tale", "Tai_Le"),
    (53, "Ugaritic", "Ugar", "Ugaritic"),
    (54, "KatakanaOrHiragana", "Hrkt", "Katakana_Or_Hiragana"),
    (55, "Buginese", "Bugi", "Buginese"),
    (56, "Glagolitic", "Glag", "Glagolitic"),
    (57, "Kharoshthi", "Khar", "Kharoshthi"),
    (58, "SylotiNagri", "Sylo", "Syloti_Nagri"),
    (59, "NewTaiLue", "Talu", "New_Tai_Lue"),
    (60, "Tifinagh", "Tfng", "Tifinagh"),
    (61, "OldPersian", "Xpeo", "Old_Persian"),
    (62, "Balinese", "Bali", "Balinese"),
    (63, "Batak", "Batk", "Batak"),
    (64, "BlisSymbols", "Blis", "Blis"),
    (65, "Brahmi", "Brah", "Brahmi"),
    (66, "Cham", "Cham", "Cham"),
    (67, "Cirth", "Cirt", "Cirt"),
    (68, "OldChurchSlavonicCyrillic", "Cyrs", "Cyrs"),
    (69, "DemoticEgyptian", "Egyd", "Egyd"),
    (70, "HieraticEgyptian", "Egyh", "Egyh"),
    (71, "EgyptianHieroglyphs", "Egyp", "Egyptian_Hieroglyphs"),
    (72, "Khutsuri", "Geok", "Geok"),
    (73, "SimplifiedHan", "Hans", "Hans"),
    (74, "TraditionalHan", "Hant", "Hant"),
    (75, "PahawhHmong", "Hmng", "Pahawh_Hmong"),
    (76, "OldHungarian", "Hung", "Old_Hungarian"),
    (77, "HarappanIndus", "Inds", "Inds"),
    (78, "Javanese", "Java", "Javanese"),
    (79, "KayahLi", "Kali", "Kayah_Li"),
    (80, "LatinFraktur", "Latf", "Latf"),
    (81, "LatinGaelic", "Latg", "Latg"),
    (82, "Lepcha", "Lepc", "Lepcha"),
    (83, "LinearA", "Lina", "Linear_A"),
    (84, "Mandaic", "Mand", "Mandaic"),
    (85, "MayanHieroglyphs", "Maya", "Maya"),
    (86, "MeroiticHieroglyphs", "Mero", "Meroitic_Hieroglyphs"),
    (87, "Nko", "Nkoo", "Nko"),
    (88, "OldTurkic", "Orkh", "Old_Turkic"),
    (89, "OldPermic", "Perm", "Old_Permic"),
    (90, "PhagsPa", "Phag", "Phags_Pa"),
    (91, "Phoenician", "Phnx", "Phoenician"),
    (92, "Miao", "Plrd", "Miao"),
    (93, "Rongorongo", "Roro", "Roro"),
    (94, "Sarati", "Sara", "Sara"),
    (95, "EstrangeloSyriac", "Syre", "Syre"),
    (96, "WesternSyriac", "Syrj", "Syrj"),
    (97, "EasternSyriac", "Syrn", "Syrn"),
    (98, "Tengwar", "Teng", "Teng"),
    (99, "Vai", "Vaii", "Vai"),
    (100, "VisibleSpeech", "Visp", "Visp"),
    (101, "Cuneiform", "Xsux", "Cuneiform"),
    (102, "UnwrittenLanguages", "Zxxx", "Zxxx"),
    (103, "Unknown", "Zzzz", "Unknown"),
    (104, "Carian", "Cari", "Carian"),
    (105, "Japanese", "Jpan", "Jpan"),
    (106, "TaiTham", "Lana", "Tai_Tham"),
    (107, "Lycian", "Lyci", "Lycian"),
    (108, "Lydian", "Lydi", "Lydian"),
    (109, "OlChiki", "Olck", "Ol_Chiki"),
    (110, "Rejang", "Rjng", "Rejang"),
    (111, "Saurashtra", "Saur", "Saurashtra"),
    (112, "SignWriting", "Sgnw", "SignWriting"),
    (113, "Sundanese", "Sund", "Sundanese"),
    (114, "Moon", "Moon", "Moon"),
    (115, "MeeteiMayek", "Mtei", "Meetei_Mayek"),
    (116, "ImperialAramaic", "Armi", "Imperial_Aramaic"),
    (117, "Avestan", "Avst", "Avestan"),
    (118, "Chakma", "Cakm", "Chakma"),
    (119, "Korean", "Kore", "Kore"),
    (120, "Kaithi", "Kthi", "Kaithi"),
    (121, "Manichaean", "Mani", "Manichaean"),
    (122, "InscriptionalPahlavi", "Phli", "Inscriptional_Pahlavi"),
    (123, "PsalterPahlavi", "Phlp", "Psalter_Pahlavi"),
    (124, "BookPahlavi", "Phlv", "Phlv"),
    (125, "InscriptionalParthian", "Prti", "Inscriptional_Parthian"),
    (126, "Samaritan", "Samr", "Samaritan"),
    (127, "TaiViet", "Tavt", "Tai_Viet"),
    (128, "MathematicalNotation", "Zmth", "Zmth"),
    (129, "Symbols", "Zsym", "Zsym"),
    (130, "Bamum", "Bamu", "Bamum"),
    (131, "Lisu", "Lisu", "Lisu"),
    (132, "NakhiGeba", "Nkgb", "Nkgb"),
    (133, "OldSouthArabian", "Sarb", "Old_South_Arabian"),
    (134, "BassaVah", "Bass", "Bassa_Vah"),
    (135, "Duployan", "Dupl", "Duployan"),
    (136, "Elbasan", "Elba", "Elbasan"),
    (137, "Grantha", "Gran", "Grantha"),
    (138, "Kpelle", "Kpel", "Kpel"),
    (139, "Loma", "Loma", "Loma"),
    (140, "MendeKikakui", "Mend", "Mende_Kikakui"),
    (141, "MeroiticCursive", "Merc", "Meroitic_Cursive"),
    (142, "OldNorthArabian", "Narb", "Old_North_Arabian"),
    (143, "Nabataean", "Nbat", "Nabataean"),
    (144, "Palmyrene", "Palm", "Palmyrene"),
    (145, "Khudawadi", "Sind", "Khudawadi"),
    (146, "WarangCiti", "Wara", "Warang_Citi"),
    (147, "Afaka", "Afak", "Afak"),
    (148, "Jurchen", "Jurc", "Jurc"),
    (149, "Mro", "Mroo", "Mro"),
    (150, "Nushu", "Nshu", "Nushu"),
    (151, "Sharada", "Shrd", "Sharada"),
    (152, "SoraSompeng", "Sora", "Sora_Sompeng"),
    (153, "Takri", "Takr", "Takri"),
    (154, "Tangut", "Tang", "Tangut"),
    (155, "Woleai", "Wole", "Wole"),
    (156, "AnatolianHieroglyphs", "Hluw", "Anatolian_Hieroglyphs"),
    (157, "Khojki", "Khoj", "Khojki"),
    (158, "Tirhuta", "Tirh", "Tirhuta"),
    (159, "CaucasianAlbanian", "Aghb", "Caucasian_Albanian"),
    (160, "Mahajani", "Mahj", "Mahajani"),
    (161, "Ahom", "Ahom", "Ahom"),
    (162, "Hatran", "Hatr", "Hatran"),
    (163, "Modi", "Modi", "Modi"),
    (164, "Multani", "Mult", "Multani"),
    (165, "PauCinHau", "Pauc", "Pau_Cin_Hau"),
    (166, "Siddham", "Sidd", "Siddham"),
    (167, "Adlam", "Adlm", "Adlam"),
    (168, "Bhaiksuki", "Bhks", "Bhaiksuki"),
    (169, "Marchen", "Marc", "Marchen"),
    (170, "Newa", "Newa", "Newa"),
    (171, "Osage", "Osge", "Osage"),
    (172, "HanWithBopomofo", "Hanb", "Hanb"),
    (173, "Jamo", "Jamo", "Jamo"),
    (174, "SymbolsEmoji", "Zsye", "Zsye"),
    (175, "MasaramGondi", "Gonm", "Masaram_Gondi"),
    (176, "Soyombo", "Soyo", "Soyombo"),
    (177, "ZanabazarSquare", "Zanb", "Zanabazar_Square"),
    (178, "Dogra", "Dogr", "Dogra"),
    (179, "GunjalaGondi", "Gong", "Gunjala_Gondi"),
    (180, "Makasar", "Maka", "Makasar"),
    (181, "Medefaidrin", "Medf", "Medefaidrin"),
    (182, "HanifiRohingya", "Rohg", "Hanifi_Rohingya"),
    (183, "Sogdian", "Sogd", "Sogdian"),
    (184, "OldSogdian", "Sogo", "Old_Sogdian"),
    (185, "Elymaic", "Elym", "Elymaic"),
    (186, "NyiakengPuachueHmong", "Hmnp", "Nyiakeng_Puachue_Hmong"),
    (187, "Nandinagari", "Nand", "Nandinagari"),
    (188, "Wancho", "Wcho", "Wancho"),
    (189, "Chorasmian", "Chrs", "Chorasmian"),
    (190, "DivesAkuru", "Diak", "Dives_Akuru"),
    (191, "KhitanSmallScript", "Kits", "Khitan_Small_Script"),
    (192, "Yezidi", "Yezi", "Yezidi"),
    (193, "CyproMinoan", "Cpmn", "Cypro_Minoan"),
    (194, "OldUyghur", "Ougr", "Old_Uyghur"),
    (195, "Tangsa", "Tnsa", "Tangsa"),
    (196, "Toto", "Toto", "Toto"),
    (197, "Vithkuqi", "Vith", "Vithkuqi"),
    (198, "Kawi", "Kawi", "Kawi"),
    (199, "NagMundari", "Nagm", "Nag_Mundari"),
    (200, "ArabicNastaliq", "Aran", "Aran"),
    (201, "Garay", "Gara", "Garay"),
    (202, "GurungKhema", "Gukh", "Gurung_Khema"),
    (203, "KiratRai", "Krai", "Kirat_Rai"),
    (204, "OlOnal", "Onao", "Ol_Onal"),
    (205, "Sunuwar", "Sunu", "Sunuwar"),
    (206, "Todhri", "Todr", "Todhri"),
    (207, "TuluTigalari", "Tutg", "Tulu_Tigalari"),
    (208, "BeriaErfe", "Berf", "Beria_Erfe"),
    (209, "Sidetic", "Sidt", "Sidetic"),
    (210, "TaiYo", "Tayo", "Tai_Yo"),
    (211, "TolongSiki", "Tols", "Tolong_Siki"),
    (212, "TraditionalHanWithLatin", "Hntl", "Hntl"),
    (213, "ProtoCuneiform", "Pcun", "Proto_Cuneiform"),
    (214, "Seal", "Seal", "Seal"),
]

GC_SHORT = [
    "Cn", "Lu", "Ll", "Lt", "Lm", "Lo", "Mn", "Me", "Mc", "Nd",
    "Nl", "No", "Zs", "Zl", "Zp", "Cc", "Cf", "Co", "Cs", "Pd",
    "Ps", "Pe", "Pc", "Po", "Sm", "Sc", "Sk", "So", "Pi", "Pf",
]
EAW_SHORT = ["N", "A", "H", "F", "Na", "W"]
BIDI_SHORT = [
    "L", "R", "EN", "ES", "ET", "AN", "CS", "B", "S", "WS",
    "ON", "LRE", "LRO", "AL", "RLE", "RLO", "PDF", "NSM", "BN",
    "FSI", "LRI", "RLI", "PDI",
]
INCB_LONG = ["None", "Consonant", "Extend", "Linker"]
GCB_LONG = [
    "Other", "Control", "CR", "Extend", "L", "LF", "LV", "LVT",
    "T", "V", "SpacingMark", "Prepend", "Regional_Indicator",
    "E_Base", "E_Base_GAZ", "E_Modifier", "Glue_After_ZWJ", "ZWJ",
]
WB_LONG = [
    "Other", "ALetter", "Format", "Katakana", "MidLetter", "MidNum",
    "Numeric", "ExtendNumLet", "CR", "Extend", "LF", "MidNumLet",
    "Newline", "Regional_Indicator", "Hebrew_Letter", "Single_Quote",
    "Double_Quote", "E_Base", "E_Base_GAZ", "E_Modifier",
    "Glue_After_ZWJ", "ZWJ", "WSegSpace",
]
LB_SHORT = [
    "XX", "AI", "AL", "B2", "BA", "BB", "BK", "CB", "CL", "CM",
    "CR", "EX", "GL", "HY", "ID", "IN", "IS", "LF", "NS", "NU",
    "OP", "PO", "PR", "QU", "SA", "SG", "SP", "SY", "ZW", "NL",
    "WJ", "H2", "H3", "JL", "JT", "JV", "CP", "CJ", "HL", "RI",
    "EB", "EM", "ZWJ", "AK", "AP", "AS", "VF", "VI", "HH",
]

EAW_LONG = ["Neutral", "Ambiguous", "Halfwidth", "Fullwidth", "Narrow", "Wide"]
BIDI_LONG = [
    "Left_To_Right", "Right_To_Left", "European_Number", "European_Separator",
    "European_Terminator", "Arabic_Number", "Common_Separator", "Paragraph_Separator",
    "Segment_Separator", "White_Space", "Other_Neutral", "Left_To_Right_Embedding",
    "Left_To_Right_Override", "Arabic_Letter", "Right_To_Left_Embedding",
    "Right_To_Left_Override", "Pop_Directional_Format", "Nonspacing_Mark",
    "Boundary_Neutral", "First_Strong_Isolate", "Left_To_Right_Isolate",
    "Right_To_Left_Isolate", "Pop_Directional_Isolate",
]
LB_LONG = [
    "Unknown", "Ambiguous", "Alphabetic", "Break_Both", "Break_After", "Break_Before",
    "Mandatory_Break", "Contingent_Break", "Close_Punctuation", "Combining_Mark",
    "Carriage_Return", "Exclamation", "Glue", "Hyphen", "Ideographic", "Inseparable",
    "Infix_Numeric", "Line_Feed", "Nonstarter", "Numeric", "Open_Punctuation",
    "Postfix_Numeric", "Prefix_Numeric", "Quotation", "Complex_Context", "Surrogate",
    "Space", "Break_Symbols", "ZWSpace", "Next_Line", "Word_Joiner", "H2", "H3",
    "JL", "JT", "JV", "Close_Parenthesis", "Conditional_Japanese_Starter",
    "Hebrew_Letter", "Regional_Indicator", "E_Base", "E_Modifier", "ZWJ", "Aksara",
    "Aksara_Prebase", "Aksara_Start", "Virama_Final", "Virama", "Unambiguous_Hyphen",
]


def _norm_key(name: str) -> str:
    return name.strip().lower().replace("_", "").replace("-", "")


def _build_map(*lists: list[str], extra: dict[str, int] | None = None) -> dict[str, int]:
    out: dict[str, int] = {}
    for names in lists:
        for i, name in enumerate(names):
            out[_norm_key(name)] = i
    if extra:
        for k, v in extra.items():
            out[_norm_key(k)] = v
    return out


GC_MAP = _build_map(GC_SHORT)
EAW_MAP = _build_map(EAW_SHORT, EAW_LONG)
BIDI_MAP = _build_map(BIDI_SHORT, BIDI_LONG)
INCB_MAP = _build_map(INCB_LONG)
GCB_MAP = _build_map(
    GCB_LONG,
    extra={"XX": 0, "CN": 1, "EX": 3, "SM": 10, "PP": 11, "RI": 12, "EB": 13, "EBG": 14, "EM": 15, "GAZ": 16},
)
WB_MAP = _build_map(
    WB_LONG,
    extra={
        "XX": 0, "LE": 1, "FO": 2, "KA": 3, "ML": 4, "MN": 5, "NU": 6, "EX": 7,
        "MB": 11, "NL": 12, "RI": 13, "HL": 14, "SQ": 15, "DQ": 16,
        "EB": 17, "EBG": 18, "EM": 19, "GAZ": 20,
    },
)
LB_MAP = _build_map(LB_SHORT, LB_LONG, extra={"Inseperable": LB_SHORT.index("IN")})


def prop_id(mapping: dict[str, int], raw: str) -> int:
    return mapping[_norm_key(raw)]


def resolve_ucd_file(ucd_dir: Path, *candidates: str, required: bool = True) -> Path | None:
    for rel in candidates:
        path = ucd_dir / rel
        if path.exists():
            return path
    if required:
        tried = ", ".join(str(ucd_dir / c) for c in candidates)
        raise FileNotFoundError(f"Missing required UCD file (tried: {tried})")
    return None

SCRIPT_IDENT = {d: ident for d, ident, _, _ in SCRIPTS}
SCRIPT_BY_SHORT = {iso: d for d, _, iso, _ in SCRIPTS}
SCRIPT_BY_NAME = {}
for _d, _ident, _iso, _lng in SCRIPTS:
    SCRIPT_BY_NAME[_lng.lower().replace("_", "").replace("-", "")] = _d
    SCRIPT_BY_NAME[_iso.lower()] = _d
    SCRIPT_BY_NAME[_ident.lower()] = _d

SCRIPT_UNKNOWN = SCRIPT_BY_SHORT["Zzzz"]
MISSING_RE = re.compile(r"^#\s*@missing:\s*([0-9A-Fa-f]+)(?:\.\.([0-9A-Fa-f]+))?;\s*([^;#\n]+)")


def iter_ucd_lines(path: Path, apply_missing: bool = False):
    """Yield `(lo, hi, fields)` from a UCD semicolon-delimited file."""
    missing = []
    explicit = []
    with path.open("r", encoding="utf-8") as fh:
        for raw in fh:
            if apply_missing and raw.startswith("#"):
                m = MISSING_RE.match(raw)
                if m:
                    lo_m = int(m.group(1), 16)
                    hi_m = int(m.group(2), 16) if m.group(2) else lo_m
                    missing.append((lo_m, hi_m, [m.group(3).strip()]))
                continue
            line = raw.split("#", 1)[0].strip()
            if not line:
                continue
            parts = [p.strip() for p in line.split(";")]
            rng = parts[0]
            if ".." in rng:
                a, b = rng.split("..", 1)
                lo, hi = int(a, 16), int(b, 16)
            else:
                lo = hi = int(rng, 16)
            explicit.append((lo, hi, parts[1:]))
    for item in missing:
        yield item
    for item in explicit:
        yield item


def fill_range(arr: bytearray, lo: int, hi: int, val: int) -> None:
    if lo < NUM_CP:
        end = min(hi, NUM_CP - 1) + 1
        arr[lo:end] = bytes([val]) * (end - lo)


def load_ucd(ucd_dir: Path) -> dict:
    script = bytearray([SCRIPT_UNKNOWN]) * NUM_CP
    gc = bytearray(NUM_CP)
    eaw = bytearray(NUM_CP)
    bidi = bytearray(NUM_CP)
    incb = bytearray(NUM_CP)
    mirrored = bytearray(NUM_CP)
    gcb = bytearray(NUM_CP)
    wb = bytearray(NUM_CP)
    lb = bytearray(NUM_CP)
    ccc = bytearray(NUM_CP)
    flags = bytearray(NUM_CP)  # bit0..6: emoji/vs/ri; bit7 unused
    id_flags = bytearray(NUM_CP)  # bit0=xids, 1=xidc, 2=ids, 3=idc

    # Surrogate default; all other @missing ranges are parsed from each UCD file header.
    fill_range(lb, 0xD800, 0xDFFF, prop_id(LB_MAP, "SG"))

    # UnicodeData.txt (handles <..., First> / <..., Last> spans)
    decomps: dict[int, tuple[int, ...]] = {}
    range_start: tuple[int, list[str]] | None = None
    with resolve_ucd_file(ucd_dir, "UnicodeData.txt").open("r", encoding="utf-8") as fh:
        for raw in fh:
            line = raw.rstrip("\r\n")
            if not line or line.startswith("#"):
                continue
            parts = line.split(";")
            cp = int(parts[0], 16)
            name = parts[1]
            if name.endswith(", First>"):
                range_start = (cp, parts)
                continue
            if name.endswith(", Last>") and range_start is not None:
                lo, sp = range_start
                range_start = None
                fill_range(gc, lo, cp, prop_id(GC_MAP, sp[2]))
                fill_range(ccc, lo, cp, int(sp[3]))
                fill_range(bidi, lo, cp, prop_id(BIDI_MAP, sp[4]))
                if sp[9] == "Y":
                    fill_range(mirrored, lo, cp, 1)
                continue
            gc[cp] = prop_id(GC_MAP, parts[2])
            ccc[cp] = int(parts[3])
            bidi[cp] = prop_id(BIDI_MAP, parts[4])
            if parts[9] == "Y":
                mirrored[cp] = 1
            dm = parts[5].strip()
            if dm and not dm.startswith("<"):
                if not (0xAC00 <= cp <= 0xD7A3):
                    decomps[cp] = tuple(int(x, 16) for x in dm.split())

    for lo, hi, flds in iter_ucd_lines(resolve_ucd_file(ucd_dir, "Scripts.txt"), apply_missing=True):
        key = flds[0].lower().replace("_", "").replace("-", "")
        fill_range(script, lo, hi, SCRIPT_BY_NAME[key])

    for lo, hi, flds in iter_ucd_lines(resolve_ucd_file(ucd_dir, "EastAsianWidth.txt"), apply_missing=True):
        fill_range(eaw, lo, hi, prop_id(EAW_MAP, flds[0]))

    for lo, hi, flds in iter_ucd_lines(resolve_ucd_file(ucd_dir, "LineBreak.txt"), apply_missing=True):
        fill_range(lb, lo, hi, prop_id(LB_MAP, flds[0]))

    for lo, hi, flds in iter_ucd_lines(resolve_ucd_file(ucd_dir, "extracted/DerivedBidiClass.txt", "DerivedBidiClass.txt"), apply_missing=True):
        fill_range(bidi, lo, hi, prop_id(BIDI_MAP, flds[0]))

    for lo, hi, flds in iter_ucd_lines(resolve_ucd_file(ucd_dir, "auxiliary/GraphemeBreakProperty.txt", "GraphemeBreakProperty.txt")):
        fill_range(gcb, lo, hi, prop_id(GCB_MAP, flds[0]))

    for lo, hi, flds in iter_ucd_lines(resolve_ucd_file(ucd_dir, "auxiliary/WordBreakProperty.txt", "WordBreakProperty.txt")):
        fill_range(wb, lo, hi, prop_id(WB_MAP, flds[0]))

    emoji_bits = {
        "Emoji": 1 << 0,
        "Emoji_Presentation": 1 << 1,
        "Emoji_Modifier": 1 << 2,
        "Emoji_Modifier_Base": 1 << 3,
        "Extended_Pictographic": 1 << 4,
    }
    for lo, hi, flds in iter_ucd_lines(resolve_ucd_file(ucd_dir, "emoji/emoji-data.txt", "emoji-data.txt")):
        bit = emoji_bits.get(flds[0])
        if bit:
            for cp in range(lo, min(hi, NUM_CP - 1) + 1):
                flags[cp] |= bit

    prop_list = resolve_ucd_file(ucd_dir, "PropList.txt", required=False)
    if prop_list is not None:
        for lo, hi, flds in iter_ucd_lines(prop_list):
            if flds[0] == "Variation_Selector":
                for cp in range(lo, min(hi, NUM_CP - 1) + 1):
                    flags[cp] |= 1 << 5
            elif flds[0] == "Regional_Indicator":
                for cp in range(lo, min(hi, NUM_CP - 1) + 1):
                    flags[cp] |= 1 << 6
    else:
        # Unicode invariant fallback when PropList.txt is absent.
        for lo, hi in [(0x180B, 0x180D), (0x180F, 0x180F), (0xFE00, 0xFE0F), (0xE0100, 0xE01EF)]:
            for cp in range(lo, hi + 1):
                flags[cp] |= 1 << 5
        for cp in range(0x1F1E6, 0x1F200):
            flags[cp] |= 1 << 6

    id_bits = {"XID_Start": 1 << 0, "XID_Continue": 1 << 1, "ID_Start": 1 << 2, "ID_Continue": 1 << 3}
    for lo, hi, flds in iter_ucd_lines(resolve_ucd_file(ucd_dir, "DerivedCoreProperties.txt")):
        if flds[0] == "InCB" and len(flds) >= 2:
            fill_range(incb, lo, hi, prop_id(INCB_MAP, flds[1]))
        else:
            bit = id_bits.get(flds[0])
            if bit:
                for cp in range(lo, min(hi, NUM_CP - 1) + 1):
                    id_flags[cp] |= bit

    # ScriptExtensions.txt
    scx: dict[int, tuple[int, ...]] = {}
    for lo, hi, flds in iter_ucd_lines(resolve_ucd_file(ucd_dir, "ScriptExtensions.txt")):
        vals = tuple(sorted(SCRIPT_BY_SHORT[c] for c in flds[0].split()))
        for cp in range(lo, min(hi, NUM_CP - 1) + 1):
            scx[cp] = vals

    # BidiMirroring.txt + BidiBrackets.txt
    bmg: dict[int, int] = {}
    for lo, hi, flds in iter_ucd_lines(resolve_ucd_file(ucd_dir, "BidiMirroring.txt")):
        tgt = int(flds[0], 16)
        for cp in range(lo, hi + 1):
            bmg[cp] = tgt
    pbt: dict[int, int] = {}
    for lo, hi, flds in iter_ucd_lines(resolve_ucd_file(ucd_dir, "BidiBrackets.txt")):
        kind = {"o": 1, "c": 2}.get(flds[1], 0)
        if kind:
            for cp in range(lo, hi + 1):
                pbt[cp] = kind
                assert cp in bmg, f"bracket U+{cp:04X} missing BidiMirroring entry"
                assert mirrored[cp] == 1, f"bracket U+{cp:04X} not Bidi_Mirrored"

    # CompositionExclusions.txt
    excl: set[int] = set()
    for lo, hi, _ in iter_ucd_lines(resolve_ucd_file(ucd_dir, "CompositionExclusions.txt")):
        for cp in range(lo, hi + 1):
            excl.add(cp)

    return dict(
        script=script, gc=gc, eaw=eaw, bidi=bidi, incb=incb, mirrored=mirrored,
        gcb=gcb, wb=wb, lb=lb, ccc=ccc, flags=flags, id_flags=id_flags,
        scx=scx, bmg=bmg, pbt=pbt, decomps=decomps, excl=excl,
    )


def pack_char_props(d: dict, cp: int) -> int:
    return (
        d["script"][cp]
        | (d["gc"][cp] << 8)
        | (d["eaw"][cp] << 13)
        | (d["bidi"][cp] << 16)
        | (d["incb"][cp] << 21)
        | (d["mirrored"][cp] << 23)
        | (d["gcb"][cp] << 24)
        | (d["wb"][cp] << 29)
        | (d["lb"][cp] << 34)
        | (d["flags"][cp] << 40)
        | (d["id_flags"][cp] << 47)
    )


def overlap_pack(unique_blocks: list[tuple[int, ...]], width: int) -> tuple[list[int], dict[tuple[int, ...], int]]:
    seqs = [list(b) for b in unique_blocks]
    for ov in range(width - 1, 0, -1):
        alive = [True] * len(seqs)
        pref: dict[tuple[int, ...], list[int]] = {}
        for j, s in enumerate(seqs):
            pref.setdefault(tuple(s[:ov]), []).append(j)
        changed = True
        while changed:
            changed = False
            for i in range(len(seqs)):
                if not alive[i]:
                    continue
                key = tuple(seqs[i][-ov:])
                cands = pref.get(key)
                if not cands:
                    continue
                for j in list(cands):
                    if j != i and alive[j] and tuple(seqs[j][:ov]) == key:
                        seqs[i].extend(seqs[j][ov:])
                        alive[j] = False
                        cands.remove(j)
                        changed = True
                        break
        seqs = [s for s, a in zip(seqs, alive) if a]
    flat: list[int] = []
    for s in seqs:
        flat.extend(s)
    pos: dict[tuple[int, ...], int] = {}
    for idx in range(len(flat) - width + 1):
        w = tuple(flat[idx : idx + width])
        if w not in pos:
            pos[w] = idx
    return flat, pos


def pack_u12_le(values: list[int]) -> bytes:
    """Pack 12-bit indices into a compact little-endian byte slice.

    Element `i` occupies `byte_off = i + (i >> 1)` shifted by `(i & 1) * 4`.
    A trailing zero byte is appended so `u16::from_le_bytes([b[bi], b[bi+1]])`
    never reads out of bounds on the last index.
    """
    n = len(values)
    out = bytearray((n * 3 + 1) // 2 + 1)
    for i, v in enumerate(values):
        assert 0 <= v < 4096, f"dict index {v} overflows 12 bits"
        bi = i + (i >> 1)
        if (i & 1) == 0:
            out[bi] = v & 0xFF
            out[bi + 1] |= (v >> 8) & 0x0F
        else:
            out[bi] |= (v & 0x0F) << 4
            out[bi + 1] = (v >> 4) & 0xFF
    return bytes(out)


def fmt_int_list(vals: list[int], per_line: int, fmt: str = "{}") -> str:
    lines = []
    for i in range(0, len(vals), per_line):
        chunk = ", ".join(fmt.format(v) for v in vals[i : i + per_line])
        lines.append(f"    {chunk},")
    return "\n".join(lines)


def fmt_byte_string(data: bytes, per_line: int = 48) -> str:
    lines = ['b"\\']
    for i in range(0, len(data), per_line):
        chunk = "".join(f"\\x{b:02X}" for b in data[i : i + per_line])
        lines.append(f"    {chunk}\\")
    lines.append('    "')
    return "\n".join(lines)


HEADER = """// @generated by tools/gen-unicode-tables.py -- DO NOT EDIT BY HAND.
// SPDX-License-Identifier: Unicode-3.0
//
// UNICODE LICENSE V3 -- COPYRIGHT AND PERMISSION NOTICE
// Copyright © 1991-2026 Unicode, Inc.
// Derived from Unicode Character Database (UCD) 18.0.0 (https://www.unicode.org/license.txt).
//
// NOTICE TO USER: Carefully read the following legal agreement. BY
// DOWNLOADING, INSTALLING, COPYING OR OTHERWISE USING DATA FILES, AND/OR
// SOFTWARE, YOU UNEQUIVOCALLY ACCEPT, AND AGREE TO BE BOUND BY, ALL OF THE
// TERMS AND CONDITIONS OF THIS AGREEMENT. IF YOU DO NOT AGREE, DO NOT
// DOWNLOAD, INSTALL, COPY, DISTRIBUTE OR USE THE DATA FILES OR SOFTWARE.
//
// Permission is hereby granted, free of charge, to any person obtaining a copy
// of data files and any associated documentation (the "Data Files") or software
// and any associated documentation (the "Software") to deal in the Data Files
// or Software without restriction, including without limitation the rights to
// use, copy, modify, merge, publish, distribute, and/or sell copies of the Data
// Files or Software, and to permit persons to whom the Data Files or Software
// are furnished to do so, provided that either (a) this copyright and permission
// notice appear with all copies of the Data Files or Software, or (b) this
// copyright and permission notice appear in associated Documentation.
//
// THE DATA FILES AND SOFTWARE ARE PROVIDED "AS IS", WITHOUT WARRANTY OF ANY
// KIND, EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF
// MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT OF
// THIRD PARTY RIGHTS. IN NO EVENT SHALL THE COPYRIGHT HOLDER OR HOLDERS INCLUDED
// IN THIS NOTICE BE LIABLE FOR ANY CLAIM, OR ANY SPECIAL INDIRECT OR
// CONSEQUENTIAL DAMAGES, OR ANY DAMAGES WHATSOEVER RESULTING FROM LOSS OF USE,
// DATA OR PROFITS, WHETHER IN AN ACTION OF CONTRACT, NEGLIGENCE OR OTHER
// TORTIOUS ACTION, ARISING OUT OF OR IN CONNECTION WITH THE USE OR PERFORMANCE
// OF THE DATA FILES OR SOFTWARE.
//
// Except as contained in this notice, the name of a copyright holder shall not
// be used in advertising or otherwise to promote the sale, use or other
// dealings in these Data Files or Software without prior written authorization
// of the copyright holder.

"""


def build_lb_pair_table() -> list[int]:
    """Build 49x49 2-bit-per-cell base UAX #14 pair table for resolved classes.

    Cell encoding at `(left, right)`:
      0 = Break (default / LB31)
      1 = Keep (unconditional no-break for resolved post-LB9 pair)
      2 = Context (requires surrounding-token / state evaluation in `linebreak.rs`)
    """
    # Effective LB1 classes: AI/SG/XX -> AL, SA -> AL (non-mark), CJ -> NS (Strict).
    # We keep the table indexed by all 49 raw LineBreakClass values for O(1) lookup.
    rows = []
    for l_idx, l in enumerate(LB_SHORT):
        row = 0
        for r_idx, r in enumerate(LB_SHORT):
            cell = 0
            # Direct mandatory / prohibited / contextual rules in precedence order (LB4..LB31):
            if l == "BK" or l == "LF" or l == "NL":
                cell = 0
            elif l == "CR":
                cell = 1 if r == "LF" else 0
            elif r in ("BK", "CR", "LF", "NL", "SP", "ZW"):
                cell = 1
            elif l in ("ZW", "CM", "ZWJ"):
                cell = 2
            elif r in ("CM", "ZWJ"):
                cell = 1
            elif l == "WJ" or r == "WJ":
                cell = 1
            elif l == "GL":
                cell = 1
            elif r == "GL":
                cell = 2 if l in ("SP", "HY", "HH") else 1
            elif r in ("CL", "CP", "EX", "SY"):
                cell = 1
            elif l == "OP":
                cell = 1
            elif l == "SP":
                cell = 2  # LB14/LB15a/LB15b/LB15c/LB15d/LB16/LB17/LB18
            elif r == "IS":
                cell = 1  # LB15d (when not preceded by SP)
            elif l in ("CL", "CP") and r == "NS":
                cell = 1  # LB16 (zero-space case; SP* handled in eval_context)
            elif l == "B2" and r == "B2":
                cell = 1  # LB17 (zero-space case; SP* handled in eval_context)
            elif l == "QU" or r == "QU":
                cell = 2  # LB15a/LB15b/LB19/LB19a depend on Pi/Pf and EastAsian
            elif l == "CB" or r == "CB":
                cell = 0
            elif r in ("BA", "HH", "HY", "NS") or l == "BB":
                cell = 1
            elif l in ("HY", "HH"):
                cell = 2  # LB20a, LB21a, LB25
            elif l == "SY" and r == "HL":
                cell = 1
            elif r == "IN":
                cell = 1
            elif (l in ("AL", "HL") and r == "NU") or (l == "NU" and r in ("AL", "HL")):
                cell = 1
            elif (l == "PR" and r in ("ID", "EB", "EM")) or (l in ("ID", "EB", "EM") and r == "PO"):
                cell = 1
            elif (l in ("PR", "PO") and r in ("AL", "HL")) or (l in ("AL", "HL") and r in ("PR", "PO")):
                cell = 1
            elif (l in ("PR", "PO") and r in ("NU", "OP")) or (l == "IS" and r == "NU") or (l == "NU" and r in ("NU", "PO", "PR")):
                cell = 1 if r != "OP" else 2
            elif (l in ("SY", "IS", "CL", "CP") and r in ("NU", "PO", "PR")):
                cell = 2  # LB25 NU (SY|IS)* (CL|CP)? x (PO|PR|NU)
            elif (l == "JL" and r in ("JL", "JV", "H2", "H3")) or (l in ("JV", "H2") and r in ("JV", "JT")) or (l in ("JT", "H3") and r == "JT"):
                cell = 1
            elif (l in ("JL", "JV", "JT", "H2", "H3") and r == "PO") or (l == "PR" and r in ("JL", "JV", "JT", "H2", "H3")):
                cell = 1
            elif l in ("AL", "HL") and r in ("AL", "HL"):
                cell = 1
            elif l in ("AP", "AK", "AS", "VI", "AL") and r in ("AK", "AS", "VF", "VI", "AL"):
                cell = 2  # LB28a (includes U+25CC dotted circle)
            elif l == "IS" and r in ("AL", "HL"):
                cell = 1
            elif (l in ("AL", "HL", "NU") and r == "OP") or (l == "CP" and r in ("AL", "HL", "NU")):
                cell = 2  # LB30 EastAsian check
            elif l == "RI" and r == "RI":
                cell = 2  # LB30a parity
            elif l == "EB" and r == "EM":
                cell = 1
            elif r == "EM":
                cell = 2  # LB30b ExtPict & Cn
            row |= cell << (r_idx * 2)
        rows.append(row)
    return rows


def generate_files(d: dict) -> tuple[dict[str, str], dict[str, int]]:
    unassigned = pack_char_props(d, 0x40000)
    nonchar = pack_char_props(d, 0x4FFFE)
    p14_ign = pack_char_props(d, 0xE0200)
    pua = pack_char_props(d, 0xF0000)

    # Verify high-plane constant islands cover 100% of 0x40000..=0x10FFFF.
    for cp in range(SUPP_END, NUM_CP):
        if PLANE14_START <= cp < PLANE14_END:
            continue
        got = pack_char_props(d, cp)
        if (cp & 0xFFFE) == 0xFFFE:
            exp = nonchar
        elif PLANE14_END <= cp <= 0xE0FFF:
            exp = p14_ign
        elif cp >= 0xF0000:
            exp = pua
        else:
            exp = unassigned
        assert got == exp, f"High-plane mismatch at U+{cp:04X}: got {got:#x}, expected {exp:#x}"

    ascii_props = [pack_char_props(d, cp) for cp in range(0x80)]

    dict_map: dict[int, int] = {}
    def intern(v: int) -> int:
        return dict_map.setdefault(v, len(dict_map))

    def collect_blocks(lo: int, hi: int) -> list[tuple[int, ...]]:
        out = []
        for base in range(lo, hi, BLOCK_SIZE):
            out.append(tuple(
                intern(unassigned if 0xD800 <= base + k <= 0xDFFF else pack_char_props(d, base + k))
                for k in range(BLOCK_SIZE)
            ))
        return out

    bmp_blocks = collect_blocks(0x80, 0x10000)
    supp_blocks = collect_blocks(SUPP_START, SUPP_END)
    p14_blocks = collect_blocks(PLANE14_START, PLANE14_END)

    dict_vals = list(dict_map.keys())
    assert len(dict_vals) < 4096, f"PROPS_DICT grew past 12-bit limit: {len(dict_vals)}"

    uniq_blocks = list(dict.fromkeys(bmp_blocks + supp_blocks + p14_blocks))
    stage2_vals, blk_pos = overlap_pack(uniq_blocks, BLOCK_SIZE)
    assert len(stage2_vals) < 65536, f"STAGE2 len {len(stage2_vals)} overflows u16"
    stage2_bytes = pack_u12_le(stage2_vals)

    bmp_idx1 = [blk_pos[b] for b in bmp_blocks]
    p14_idx1 = [blk_pos[b] for b in p14_blocks]
    supp_pages = [
        tuple(blk_pos[b] for b in supp_blocks[i : i + BLOCKS_PER_PAGE])
        for i in range(0, len(supp_blocks), BLOCKS_PER_PAGE)
    ]
    uniq_pages = list(dict.fromkeys(supp_pages))
    supp_idx2, page_pos = overlap_pack(uniq_pages, BLOCKS_PER_PAGE)
    assert len(supp_idx2) < 65536
    supp_idx1 = [page_pos[p] for p in supp_pages]

    # ScriptExtensions compact range table:
    # meta: lo (21b) | (len_m1 << 21) (6b) | (pool_len << 27) (5b)
    scx = d["scx"]
    scx_ranges = []
    for cp in sorted(scx):
        vals = scx[cp]
        if scx_ranges and scx_ranges[-1][1] + 1 == cp and scx_ranges[-1][2] == vals and (cp - scx_ranges[-1][0]) < 63:
            scx_ranges[-1][1] = cp
        else:
            scx_ranges.append([cp, cp, vals])
    scx_pool: list[int] = []
    scx_pool_map: dict[tuple[int, ...], int] = {}
    scx_meta: list[int] = []
    scx_off: list[int] = []
    for lo, hi, vals in scx_ranges:
        off = scx_pool_map.get(vals)
        if off is None:
            off = len(scx_pool)
            scx_pool_map[vals] = off
            scx_pool.extend(vals)
        assert len(vals) < 32 and (hi - lo) < 64
        scx_meta.append(lo | ((hi - lo) << 21) | (len(vals) << 27))
        scx_off.append(off)

    # BidiMirroring + BidiBrackets: u32 = cp:21 | pbt:2 << 21 | ovf:1 << 23 | delta_or_idx:8 << 24
    bidi_entries: list[int] = []
    bidi_overflow: list[int] = []
    for cp in sorted(d["bmg"]):
        tgt = d["bmg"][cp]
        kind = d["pbt"].get(cp, 0)
        delta = tgt - cp
        if -128 <= delta <= 127:
            bidi_entries.append(cp | (kind << 21) | ((delta & 0xFF) << 24))
        else:
            idx = len(bidi_overflow)
            assert idx < 256
            bidi_overflow.append(tgt)
            bidi_entries.append(cp | (kind << 21) | (1 << 23) | (idx << 24))

    # CCC ranges: u32 = lo:21 | len_m1:3 << 21 | ccc:8 << 24
    ccc = d["ccc"]
    ccc_ranges: list[list[int]] = []
    for cp in range(NUM_CP):
        if 0xD800 <= cp <= 0xDFFF:
            continue
        v = ccc[cp]
        if v == 0:
            continue
        if ccc_ranges and ccc_ranges[-1][1] + 1 == cp and ccc_ranges[-1][2] == v and (cp - ccc_ranges[-1][0]) < 7:
            ccc_ranges[-1][1] = cp
        else:
            ccc_ranges.append([cp, cp, v])
    ccc_packed = [lo | ((hi - lo) << 21) | (v << 24) for lo, hi, v in ccc_ranges]

    # Canonical decompositions (excluding Hangul)
    decomps = d["decomps"]
    cjk_bmp = [0] * (CJK_BMP_END - CJK_BMP_START + 1)
    cjk_supp = bytearray((CJK_SUPP_END - CJK_SUPP_START + 1) * 3)
    bmp1_k: list[int] = []
    bmp1_v: list[int] = []
    supp1: list[int] = []  # cp:21 | (val:21 << 21)
    bmp2_k: list[int] = []
    bmp2_v: list[int] = []  # a:16 | (b:16 << 16)
    supp2: list[int] = []  # cp:21 | (a:21 << 21) | (b:21 << 42)
    for cp in sorted(decomps):
        xs = decomps[cp]
        if len(xs) == 1:
            t = xs[0]
            if CJK_BMP_START <= cp <= CJK_BMP_END and t < 0x10000:
                cjk_bmp[cp - CJK_BMP_START] = t
            elif CJK_SUPP_START <= cp <= CJK_SUPP_END:
                o = (cp - CJK_SUPP_START) * 3
                cjk_supp[o] = t & 0xFF
                cjk_supp[o + 1] = (t >> 8) & 0xFF
                cjk_supp[o + 2] = (t >> 16) & 0xFF
            elif cp < 0x10000 and t < 0x10000:
                bmp1_k.append(cp)
                bmp1_v.append(t)
            else:
                supp1.append(cp | (t << 21))
        else:
            assert len(xs) == 2
            a, b = xs
            if cp < 0x10000 and a < 0x10000 and b < 0x10000:
                bmp2_k.append(cp)
                bmp2_v.append(a | (b << 16))
            else:
                supp2.append(cp | (a << 21) | (b << 42))

    # Canonical compositions (non-Hangul, starter ccc == 0, not excluded)
    excl = d["excl"]
    comp_bmp_pairs: list[tuple[int, int]] = []
    comp_supp: list[int] = []
    for cp, xs in decomps.items():
        if len(xs) == 2 and ccc[xs[0]] == 0 and cp not in excl:
            a, b = xs
            if cp < 0x10000 and a < 0x10000 and b < 0x10000:
                comp_bmp_pairs.append(((a << 16) | b, cp))
            else:
                comp_supp.append((a << 42) | (b << 21) | cp)
    comp_bmp_pairs.sort()
    comp_supp.sort()
    comp_bmp_k = [k for k, _ in comp_bmp_pairs]
    comp_bmp_v = [v for _, v in comp_bmp_pairs]

    lb_rows = build_lb_pair_table()

    # Format Rust source files (every file strictly <= 600 lines)
    iso_lines = []
    for i in range(0, len(SCRIPTS), 8):
        chunk = ", ".join(f"*b\"{iso}\"" for _, _, iso, _ in SCRIPTS[i : i + 8])
        iso_lines.append(f"    {chunk},")
    pool_lines = []
    for i in range(0, len(scx_pool), 10):
        chunk = ", ".join(f"Script::{SCRIPT_IDENT[s]}" for s in scx_pool[i : i + 10])
        pool_lines.append(f"    {chunk},")

    files: dict[str, str] = {}
    files["mod.rs"] = (
        HEADER
        + "pub mod ascii;\n"
        + "pub mod bidi;\n"
        + "pub mod bmp;\n"
        + "pub mod ccc;\n"
        + "pub mod comp;\n"
        + "pub mod decomp;\n"
        + "pub mod dict;\n"
        + "pub mod lb;\n"
        + "pub mod scripts;\n"
        + "pub mod stage2;\n"
        + "pub mod supp;\n\n"
        + f"pub const UNASSIGNED_RAW: u64 = 0x{unassigned:016X};\n"
        + f"pub const NONCHARACTER_RAW: u64 = 0x{nonchar:016X};\n"
        + f"pub const PLANE14_IGNORABLE_RAW: u64 = 0x{p14_ign:016X};\n"
        + f"pub const PRIVATE_USE_RAW: u64 = 0x{pua:016X};\n"
    )
    files["ascii.rs"] = (
        HEADER
        + f"pub static ASCII_PROPS: [u64; {len(ascii_props)}] = [\n"
        + fmt_int_list(ascii_props, 4, "0x{:016X}")
        + "\n];\n"
    )
    files["bmp.rs"] = (
        HEADER
        + f"pub static BMP_IDX1: [u16; {len(bmp_idx1)}] = [\n"
        + fmt_int_list(bmp_idx1, 16)
        + "\n];\n"
    )
    files["supp.rs"] = (
        HEADER
        + f"pub static SUPP_IDX1: [u16; {len(supp_idx1)}] = [\n"
        + fmt_int_list(supp_idx1, 16)
        + "\n];\n\n"
        + f"pub static SUPP_IDX2: [u16; {len(supp_idx2)}] = [\n"
        + fmt_int_list(supp_idx2, 16)
        + "\n];\n\n"
        + f"pub static PLANE14_IDX1: [u16; {len(p14_idx1)}] = [\n"
        + fmt_int_list(p14_idx1, 16)
        + "\n];\n"
    )
    files["stage2.rs"] = (
        HEADER
        + f"/// 12-bit little-endian packed `PROPS_DICT` indices ({len(stage2_vals)} entries).\n"
        + f"pub static STAGE2: [u8; {len(stage2_bytes)}] = *"
        + fmt_byte_string(stage2_bytes, 48)
        + ";\n"
    )
    files["dict.rs"] = (
        HEADER
        + f"pub static PROPS_DICT: [u64; {len(dict_vals)}] = [\n"
        + fmt_int_list(dict_vals, 4, "0x{:016X}")
        + "\n];\n"
    )
    files["scripts.rs"] = (
        HEADER
        + "use crate::Script;\n\n"
        + f"pub static SCRIPT_ISO15924: [[u8; 4]; {len(SCRIPTS)}] = [\n"
        + "\n".join(iso_lines)
        + "\n];\n\n"
        + f"pub static SCRIPT_EXT_META: [u32; {len(scx_meta)}] = [\n"
        + fmt_int_list(scx_meta, 8, "0x{:008X}")
        + "\n];\n\n"
        + f"pub static SCRIPT_EXT_OFF: [u16; {len(scx_off)}] = [\n"
        + fmt_int_list(scx_off, 16)
        + "\n];\n\n"
        + f"pub static SCRIPT_EXT_POOL: [Script; {len(scx_pool)}] = [\n"
        + "\n".join(pool_lines)
        + "\n];\n"
    )
    files["bidi.rs"] = (
        HEADER
        + f"pub static BIDI_MIRROR_BRACKETS: [u32; {len(bidi_entries)}] = [\n"
        + fmt_int_list(bidi_entries, 8, "0x{:008X}")
        + "\n];\n\n"
        + f"pub static BIDI_MIRROR_OVERFLOW: [u32; {len(bidi_overflow)}] = [\n"
        + fmt_int_list(bidi_overflow, 8, "0x{:008X}")
        + "\n];\n"
    )
    files["ccc.rs"] = (
        HEADER
        + f"pub static CCC_RANGES: [u32; {len(ccc_packed)}] = [\n"
        + fmt_int_list(ccc_packed, 8, "0x{:008X}")
        + "\n];\n"
    )
    files["decomp.rs"] = (
        HEADER
        + f"pub const CJK_BMP_START: u32 = 0x{CJK_BMP_START:004X};\n"
        + f"pub const CJK_BMP_END: u32 = 0x{CJK_BMP_END:004X};\n"
        + f"pub const CJK_SUPP_START: u32 = 0x{CJK_SUPP_START:005X};\n"
        + f"pub const CJK_SUPP_END: u32 = 0x{CJK_SUPP_END:005X};\n\n"
        + f"pub static DECOMP_CJK_BMP: [u16; {len(cjk_bmp)}] = [\n"
        + fmt_int_list(cjk_bmp, 16, "0x{:004X}")
        + "\n];\n\n"
        + f"pub static DECOMP_CJK_SUPP: [u8; {len(cjk_supp)}] = *"
        + fmt_byte_string(bytes(cjk_supp), 48)
        + ";\n\n"
        + f"pub static DECOMP_BMP1_KEYS: [u16; {len(bmp1_k)}] = [\n"
        + fmt_int_list(bmp1_k, 16, "0x{:004X}")
        + "\n];\n\n"
        + f"pub static DECOMP_BMP1_VALS: [u16; {len(bmp1_v)}] = [\n"
        + fmt_int_list(bmp1_v, 16, "0x{:004X}")
        + "\n];\n\n"
        + f"pub static DECOMP_SUPP1: [u64; {len(supp1)}] = [\n"
        + fmt_int_list(supp1, 4, "0x{:016X}")
        + "\n];\n\n"
        + f"pub static DECOMP_BMP2_KEYS: [u16; {len(bmp2_k)}] = [\n"
        + fmt_int_list(bmp2_k, 16, "0x{:004X}")
        + "\n];\n\n"
        + f"pub static DECOMP_BMP2_VALS: [u32; {len(bmp2_v)}] = [\n"
        + fmt_int_list(bmp2_v, 8, "0x{:008X}")
        + "\n];\n\n"
        + f"pub static DECOMP_SUPP2: [u64; {len(supp2)}] = [\n"
        + fmt_int_list(supp2, 4, "0x{:016X}")
        + "\n];\n"
    )
    files["comp.rs"] = (
        HEADER
        + f"pub static COMP_BMP_KEYS: [u32; {len(comp_bmp_k)}] = [\n"
        + fmt_int_list(comp_bmp_k, 8, "0x{:008X}")
        + "\n];\n\n"
        + f"pub static COMP_BMP_VALS: [u16; {len(comp_bmp_v)}] = [\n"
        + fmt_int_list(comp_bmp_v, 16, "0x{:004X}")
        + "\n];\n\n"
        + f"pub static COMP_SUPP: [u64; {len(comp_supp)}] = [\n"
        + fmt_int_list(comp_supp, 4, "0x{:016X}")
        + "\n];\n"
    )
    files["lb.rs"] = (
        HEADER
        + f"/// 49x49 2-bit-per-cell base UAX #14 pair table (`0=Break, 1=Keep, 2=Context`).\n"
        + f"pub static LB_PAIR_TABLE: [u128; {len(lb_rows)}] = [\n"
        + fmt_int_list(lb_rows, 2, "0x{:025X}")
        + "\n];\n"
    )

    sizes = {
        "ascii": len(ascii_props) * 8,
        "bmp": len(bmp_idx1) * 2,
        "supp": (len(supp_idx1) + len(supp_idx2) + len(p14_idx1)) * 2,
        "stage2": len(stage2_bytes),
        "dict": len(dict_vals) * 8,
        "scripts": len(SCRIPTS) * 4 + len(scx_meta) * 4 + len(scx_off) * 2 + len(scx_pool),
        "bidi": (len(bidi_entries) + len(bidi_overflow)) * 4,
        "ccc": len(ccc_packed) * 4,
        "decomp": (
            len(cjk_bmp) * 2 + len(cjk_supp) + len(bmp1_k) * 4 + len(supp1) * 8
            + len(bmp2_k) * 6 + len(supp2) * 8
        ),
        "comp": len(comp_bmp_k) * 6 + len(comp_supp) * 8,
        "lb": len(lb_rows) * 16,
    }
    return files, sizes


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--ucd-dir", type=Path, required=True, help="Path to unpacked Unicode UCD directory")
    ap.add_argument(
        "--out-dir",
        type=Path,
        default=Path(__file__).resolve().parent.parent / "crates" / "rune-unicode" / "src" / "tables",
        help="Destination directory for generated Rust table modules",
    )
    ap.add_argument("--verify", action="store_true", help="Verify checked-in tables match generated output")
    args = ap.parse_args()

    data = load_ucd(args.ucd_dir)
    files, sizes = generate_files(data)

    total = sum(sizes.values())
    for name, content in sorted(files.items()):
        nlines = content.count("\n")
        assert nlines <= 600, f"Generated {name} has {nlines} lines (> 600 cap)"

    if args.verify:
        mismatches = []
        for name, expected in sorted(files.items()):
            path = args.out_dir / name
            if not path.exists():
                mismatches.append(f"missing: {path}")
                continue
            actual = path.read_text(encoding="utf-8")
            if actual != expected:
                mismatches.append(f"differs: {path}")
        if mismatches:
            for m in mismatches:
                print(m, file=sys.stderr)
            return 1
        print(f"OK: all {len(files)} generated tables match ({total} B / {total / 1024:.2f} KiB)")
        return 0

    args.out_dir.mkdir(parents=True, exist_ok=True)
    for name, content in sorted(files.items()):
        (args.out_dir / name).write_text(content, encoding="utf-8", newline="\n")
    print(f"Wrote {len(files)} files to {args.out_dir} ({total} B / {total / 1024:.2f} KiB):")
    for k, v in sizes.items():
        print(f"  {k:10s}: {v:6d} B ({v / 1024:5.2f} KiB)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())