// @generated -- DO NOT EDIT BY HAND.
// SPDX-License-Identifier: Unicode-3.0
//
// UNICODE LICENSE V3 -- COPYRIGHT AND PERMISSION NOTICE
// Copyright © 1991-2025 Unicode, Inc. All rights reserved.
// Derived from Unicode CLDR (decimal symbols and numbering systems) (https://www.unicode.org/license.txt).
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
//! Compact CLDR decimal formatting and digit-system tables (273 locale keys, 27 numbering systems).

#![forbid(unsafe_code)]

use rune_core::DecimalSymbols;

use super::{LocaleId, lookup_packed};
use crate::Decimal;

/// Default CLDR root (`und`) decimal symbols index.
pub(super) const ROOT_SYM: u8 = 14;
pub(super) const LATN_NU: u8 = 14;
const HANIDEC_NU: u8 = 8;
/// CLDR root `arab` (`\u{061C}-`, `٫`, `٬`) and `arabext` (`\u{200E}-\u{200E}`, `٫`, `٬`) symbol records.
const ARAB_SYM: u8 = 2;
const ARABEXT_SYM: u8 = 22;

/// `(minus_prefix, plus_prefix)` pairs (all CLDR decimal suffixes are empty).
const AFFIXES: [(&str, &str); 6] = [
    ("-", "+"),
    ("\u{200E}-", "\u{200E}+"),
    ("\u{61C}-", "\u{61C}+"),
    ("\u{2212}", "+"),
    ("\u{200E}\u{2212}", "\u{200E}+"),
    ("\u{200E}-\u{200E}", "\u{200E}+\u{200E}"),
];

const DEC_CHARS: [char; 3] = [',', '.', '\u{66B}'];
const GRP_CHARS: [char; 8] = ['\u{A0}', ',', '\u{66C}', '.', '\'', '\u{202F}', '\u{2E41}', '\u{60C}'];

/// Zero digit for each numbering system (`hanidec` uses `HANIDEC_DIGITS` because it is non-contiguous).
const NU_ZERO: [char; 27] = [
    '\u{1E950}', '\u{660}', '\u{6F0}', '\u{9E6}', '\u{11136}', '\u{966}', '\u{AE6}', '\u{A66}', '\u{3007}', '\u{1E140}',
    '\u{A9D0}', '\u{17E0}', '\u{CE6}', '\u{ED0}', '0', '\u{D66}', '\u{1810}', '\u{ABF0}', '\u{1040}', '\u{7C0}',
    '\u{1C50}', '\u{B66}', '\u{BE6}', '\u{C66}', '\u{E50}', '\u{F20}', '\u{A620}',
];
const HANIDEC_DIGITS: [char; 10] = [
    '\u{3007}', '\u{4E00}', '\u{4E8C}', '\u{4E09}', '\u{56DB}',
    '\u{4E94}', '\u{516D}', '\u{4E03}', '\u{516B}', '\u{4E5D}',
];

/// Packed `u16`: `affix(3) | dec(2)<<3 | grp(3)<<5 | nu(5)<<8 | sec_is_2(1)<<13 | (min-1)(2)<<14`.
/// All 48 CLDR decimal symbol records use `primary = 3`.
const SYM_RECS: [u16; 48] = [
    0xe00, 0xe29, 0x152, 0xe61, 0x2328, 0xe60, 0xe08, 0x4e00, 0x528, 0x2e28, 0xe88, 0x8e28,
    0xea0, 0x4e60, 0xe28, 0x4e03, 0xe63, 0x254, 0xc8, 0xe03, 0xe80, 0x4e88, 0x255, 0x328,
    0x2528, 0x1228, 0x13e8, 0x1428, 0x14a, 0x4e63, 0x2628, 0x2728, 0x828, 0xa60, 0xb60, 0xc28,
    0xd60, 0xe2c, 0xec8, 0xee8, 0xe64, 0x2f28, 0x3528, 0x3628, 0x1628, 0x3728, 0x1728, 0x1828,
];

const SYM_KEYS: &[u8] = b"\
    afarar\x1earabar-BHar-BH\x1elatnar-DJar-DJ\x1elatnar-DZar-EGar-EG\x1elatnar-ERar-ER\x1elatnar-IL\
    ar-IL\x1elatnar-IQar-IQ\x1elatnar-JOar-JO\x1elatnar-KMar-KM\x1elatnar-KWar-KW\x1elatnar-LBar-LB\
    \x1elatnar-LYar-MAar-MRar-MR\x1elatnar-OMar-OM\x1elatnar-PSar-PS\x1elatnar-QAar-QA\x1elatnar-SAa\
    r-SA\x1elatnar-SDar-SD\x1elatnar-SOar-SO\x1elatnar-SSar-SS\x1elatnar-SYar-SY\x1elatnar-TDar-TD\
    \x1elatnar-TNar-YEar-YE\x1elatnasas\x1elatnastazbabebgbgcbgc\x1elatnbhobho\x1elatnblobnbn\x1elat\
    nbrbrxbrx\x1edevabsbs-Cyrlbuacacscvdadede-ATde-CHde-LIdoi\x1edevadsbeeelen-ATen-BEen-CHen-CZen-D\
    Een-DKen-EEen-ESen-FIen-FRen-GEen-HUen-IDen-INen-ITen-LTen-LVen-NLen-NOen-PLen-PTen-ROen-SEen-SI\
    en-SKen-UAen-ZAeoeses-419es-ARes-BOes-CLes-COes-CRes-ECes-PYes-UYes-VEeteufafa\x1elatnff-Adlmff-\
    Adlm\x1elatnfifofrfr-CAfr-CHfr-LUfr-MAfyglgugu\x1egujrhehihi\x1edevahrhsbhthuhyiaidieisitit-CHjv\
    jv\x1ejavakakeakgpkkkm\x1ekhmrkn\x1ekndakokkok\x1edevakok-Latnksks\x1elatnkukxvkxv-Devakxv-Deva\
    \x1edevakxv-Oryakxv-Orya\x1eoryakxv-Telukxv-Telu\x1etelukylblijlmololo\x1elaooltlvmai\x1edevamkm\
    lml\x1emlymmnimni\x1elatnmrmr\x1elatnms-BNms-IDmymy\x1elatnndsnene\x1elatnnlnonqonqo\x1elatnocor\
    or\x1eoryapapa\x1eguruplpmspsps\x1elatnptpt-AOpt-PTqu-BOrajraj\x1elatnrmroruru-UArwsasa\x1elatns\
    ahsatsat\x1elatnscscnsdsd\x1elatnskslsqsrsr-Latnsusvsw-CDszltata\x1etamldecta-MYta-MY\x1etamldec\
    ta-SGta-SG\x1etamldectete\x1etelutgth\x1ethaitktntrtttyvug\x1earabextukundurur\x1earabextur-INur\
    -IN\x1elatnuzuz-Cyrlvecvivmwwoxhxnrxnr\x1edevayrlyue\x1ehanidecyue-Hans\x1ehanideczh\x1ehanidecz\
    h-Hant\x1ehanidec\
";
static SYM_OFFS: [u16; 274] = [
    0, 2, 4, 11, 16, 26, 31, 41, 46, 51, 61, 66, 76, 81, 91, 96,
    106, 111, 121, 126, 136, 141, 151, 156, 166, 171, 176, 181, 191, 196, 206, 211,
    221, 226, 236, 241, 251, 256, 266, 271, 281, 286, 296, 301, 311, 316, 326, 331,
    336, 346, 348, 355, 358, 360, 362, 364, 366, 369, 377, 380, 388, 391, 393, 400,
    402, 405, 413, 415, 422, 425, 427, 429, 431, 433, 435, 440, 445, 450, 458, 461,
    463, 465, 470, 475, 480, 485, 490, 495, 500, 505, 510, 515, 520, 525, 530, 535,
    540, 545, 550, 555, 560, 565, 570, 575, 580, 585, 590, 595, 600, 602, 604, 610,
    615, 620, 625, 630, 635, 640, 645, 650, 655, 657, 659, 661, 668, 675, 687, 689,
    691, 693, 698, 703, 708, 713, 715, 717, 719, 726, 728, 730, 737, 739, 742, 744,
    746, 748, 750, 752, 754, 756, 758, 763, 765, 772, 774, 777, 780, 782, 789, 796,
    799, 807, 815, 817, 824, 826, 829, 837, 850, 858, 871, 879, 892, 894, 896, 899,
    902, 904, 911, 913, 915, 923, 925, 927, 934, 937, 945, 947, 954, 959, 964, 966,
    973, 976, 978, 985, 987, 989, 992, 1000, 1002, 1004, 1011, 1013, 1020, 1022, 1025, 1027,
    1034, 1036, 1041, 1046, 1051, 1054, 1062, 1064, 1066, 1068, 1073, 1075, 1077, 1084, 1087, 1090,
    1098, 1100, 1103, 1105, 1112, 1114, 1116, 1118, 1120, 1127, 1129, 1131, 1136, 1139, 1141, 1151,
    1156, 1169, 1174, 1187, 1189, 1196, 1198, 1205, 1207, 1209, 1211, 1213, 1216, 1226, 1228, 1231,
    1233, 1243, 1248, 1258, 1260, 1267, 1270, 1272, 1275, 1277, 1279, 1282, 1290, 1293, 1304, 1320,
    1330, 1345,
];
static SYM_VALS: [u8; 273] = [
    0, 1, 2, 2, 1, 2, 1, 3, 2, 1, 2, 1, 2, 1, 2, 1, 2, 1, 2, 1,
    2, 1, 2, 3, 3, 3, 2, 3, 2, 1, 2, 1, 2, 1, 2, 1, 2, 1, 2, 1,
    2, 1, 2, 1, 2, 1, 3, 2, 1, 4, 9, 5, 5, 6, 7, 7, 8, 14, 8, 14,
    0, 4, 9, 0, 9, 24, 5, 5, 0, 5, 0, 0, 5, 5, 0, 10, 10, 8, 5, 11,
    5, 5, 5, 10, 0, 5, 5, 0, 5, 0, 12, 12, 0, 5, 9, 5, 0, 0, 5, 0,
    5, 0, 5, 0, 5, 0, 0, 0, 12, 13, 14, 5, 5, 5, 5, 0, 5, 5, 5, 5,
    15, 16, 17, 37, 18, 38, 19, 16, 12, 0, 20, 5, 5, 5, 5, 9, 30, 1, 9, 24,
    16, 5, 0, 7, 7, 13, 5, 7, 5, 13, 21, 5, 33, 7, 0, 5, 0, 34, 35, 9,
    24, 9, 22, 39, 5, 9, 9, 24, 9, 42, 9, 45, 0, 5, 5, 20, 5, 36, 19, 7,
    8, 5, 9, 41, 23, 14, 24, 9, 5, 5, 25, 14, 5, 24, 9, 5, 19, 26, 39, 0,
    9, 42, 9, 31, 7, 5, 22, 40, 5, 0, 7, 5, 8, 14, 12, 5, 0, 7, 5, 24,
    9, 0, 27, 14, 5, 5, 28, 14, 0, 29, 7, 5, 5, 5, 19, 5, 0, 9, 43, 14,
    44, 14, 44, 9, 46, 0, 47, 0, 10, 5, 0, 6, 22, 0, 14, 1, 22, 22, 1, 0,
    0, 12, 5, 5, 5, 6, 9, 24, 5, 32, 32, 32, 32,
];

const NU_KEYS: &[u8] = b"\
    adlmarabarabextbengcakmdevagujrguruhanidechmnpjavakhmrkndalaoolatnmlymmongmteimymrnkooolckoryata\
    mldecteluthaitibtvaii\
";
const NU_OFFS: [u16; 28] = [
    0, 4, 8, 15, 19, 23, 27, 31, 35, 42, 46, 50, 54, 58, 62, 66,
    70, 74, 78, 82, 86, 90, 94, 101, 105, 109, 113, 117,
];
const NU_VALS: [u8; 27] = [
    0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19,
    20, 21, 22, 23, 24, 25, 26,
];

fn lookup_numsys(name: &str) -> Option<u8> {
    lookup_packed(NU_KEYS, &NU_OFFS, &NU_VALS, name.as_bytes())
}

/// Resolves `(sym_idx, nu_idx)` with numbering-system-aware `-u-nu-*` fallback.
pub(super) fn resolve(locale: &LocaleId) -> (u8, u8) {
    let explicit_nu = locale.numsys();
    let explicit_sym = explicit_nu.and_then(|nu| {
        let mut found = None;
        locale.for_each_fallback(|tag| {
            if found.is_none() {
                let mut buf = [0u8; 32];
                let tb = tag.as_bytes();
                let nb = nu.as_bytes();
                if tb.len() + 1 + nb.len() <= buf.len() {
                    buf[..tb.len()].copy_from_slice(tb);
                    buf[tb.len()] = 0x1E;
                    buf[tb.len() + 1..tb.len() + 1 + nb.len()].copy_from_slice(nb);
                    found = lookup_packed(SYM_KEYS, &SYM_OFFS, &SYM_VALS, &buf[..tb.len() + 1 + nb.len()]);
                }
            }
        });
        found
    });
    let explicit_nu_idx = explicit_nu.and_then(lookup_numsys);
    let sym = if let Some(s) = explicit_sym {
        s
    } else {
        let mut base = None;
        locale.for_each_fallback(|tag| {
            if base.is_none() {
                base = lookup_packed(SYM_KEYS, &SYM_OFFS, &SYM_VALS, tag.as_bytes());
            }
        });
        let base_sym = base.unwrap_or(ROOT_SYM);
        let base_nu = ((SYM_RECS[usize::from(base_sym)] >> 8) & 0x1F) as u8;
        match explicit_nu {
            Some("arab") if explicit_nu_idx != Some(base_nu) => ARAB_SYM,
            Some("arabext") if explicit_nu_idx != Some(base_nu) => ARABEXT_SYM,
            _ => base_sym,
        }
    };
    let default_nu = ((SYM_RECS[usize::from(sym)] >> 8) & 0x1F) as u8;
    let nu = explicit_nu_idx.unwrap_or(default_nu);
    (sym, nu)
}

pub(super) fn symbols(sym: u8) -> DecimalSymbols {
    let rec = SYM_RECS[usize::from(sym)];
    let dec = DEC_CHARS[usize::from((rec >> 3) & 0x03)];
    let grp = GRP_CHARS[usize::from((rec >> 5) & 0x07)];
    DecimalSymbols::new(dec, Some(grp))
}

#[inline]
fn push_digit(out: &mut String, b: u8, nu: u8) {
    if nu == LATN_NU {
        out.push(char::from(b));
    } else if nu == HANIDEC_NU {
        out.push(HANIDEC_DIGITS[usize::from(b - b'0')]);
    } else if let Some(ch) = char::from_u32(NU_ZERO[usize::from(nu)] as u32 + u32::from(b - b'0')) {
        out.push(ch);
    }
}

fn push_digits(out: &mut String, digits: &str, nu: u8) {
    if nu == LATN_NU {
        out.push_str(digits);
    } else {
        for b in digits.bytes() {
            push_digit(out, b, nu);
        }
    }
}

pub(super) fn format_decimal(sym: u8, nu: u8, value: &Decimal) -> String {
    let (sign, unsigned) = value.split_sign();
    let (int_part, frac_part) = unsigned.split_once('.').unwrap_or((unsigned, ""));
    let rec = SYM_RECS[usize::from(sym)];
    let (minus_pre, plus_pre) = AFFIXES[usize::from(rec & 0x07)];
    let dec = DEC_CHARS[usize::from((rec >> 3) & 0x03)];
    let grp = GRP_CHARS[usize::from((rec >> 5) & 0x07)];
    let sec: usize = if (rec >> 13) & 1 != 0 { 2 } else { 3 };
    let min_group = usize::from((rec >> 14) & 0x03) + 1;
    let len = int_part.len();
    let use_group = len > 2 + min_group;

    let mut out = String::with_capacity(len + frac_part.len() + 8);
    match sign {
        Some('-') => out.push_str(minus_pre),
        Some('+') => out.push_str(plus_pre),
        _ => {}
    }
    if use_group {
        for (idx, b) in int_part.bytes().enumerate() {
            push_digit(&mut out, b, nu);
            let mag = len - 1 - idx;
            if mag >= 3 && (mag - 3) % sec == 0 {
                out.push(grp);
            }
        }
    } else {
        push_digits(&mut out, int_part, nu);
    }
    if !frac_part.is_empty() {
        out.push(dec);
        push_digits(&mut out, frac_part, nu);
    }
    out
}
