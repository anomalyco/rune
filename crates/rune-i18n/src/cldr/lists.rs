// @generated -- DO NOT EDIT BY HAND.
// SPDX-License-Identifier: Unicode-3.0
//
// UNICODE LICENSE V3 -- COPYRIGHT AND PERMISSION NOTICE
// Copyright © 1991-2025 Unicode, Inc. All rights reserved.
// Derived from Unicode CLDR (wide list patterns) (https://www.unicode.org/license.txt).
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
//! Compact CLDR wide conjunction/disjunction list formatting (147 `and`, 132 `or` locale keys)
//! plus zero-regex Spanish (`y->e`, `o->u`) and Hebrew (`\u{05D5}->\u{05D5}\u{2011}`) phonetic rules.

#![forbid(unsafe_code)]

use super::{LocaleId, lookup_packed};

pub(super) const ROOT_AND: u8 = 104;
pub(super) const ROOT_OR: u8 = 99;
const ES_AND_PAT: u8 = 30;
const HE_AND_PAT: u8 = 42;
const ES_OR_PAT: u8 = 26;
const SAME_AS_END: u16 = 0xFFFF;

const POOL: &str = "\
    ,  en , ne  ne \u{1363}  \u{12A5}\u{1293}  \u{648} \u{986}\u{9F0}\u{9C1}  y  v\u{259}  \u{4BB}\
    \u{4D9}\u{43C}  \u{456}  \u{438}  na  \u{98F}\u{9AC}\u{982}  ha , \u{906}\u{930}\u{94B}  \u{906}\
    \u{930}\u{94B}  i , ug  ug , \u{13A0}\u{13B4}  \u{13A0}\u{13B4}  a\u{A0} \u{140A}\u{1420}\
    \u{1418}  \u{442}\u{430}\u{442}\u{430} , a(c)  a(c)  og  und , \u{924}\u{947}  \u{924}\u{947}  a\
    \x20, kple  kple  \u{3BA}\u{3B1}\u{3B9} , and  and  kaj  ja  eta \u{60C}\u{200F} \u{60C} \u{648}  \
    \u{648} \u{2E41} \u{2E41} \u{1E92B}  \u{1E92B} , at  at , og  et  agus  e  \u{A85}\u{AA8}\u{AC7}\
    \x20, da  da  \u{5D5}, \u{914}\u{930}  \u{914}\u{930} , aur  aur  \u{E9}s  \u{587} , dan  dan , na \
    \u{3001}\u{A30B}\u{A180}, lan  lan  \u{10D3}\u{10D0}  kar  \u{436}\u{4D9}\u{43D}\u{435} \u{60C} \
    \x20\u{62C}\u{627}\u{646}\u{6D5}  \u{1793}\u{17B7}\u{1784}  \u{1793}\u{17B7}\u{1784}\u{200B}, \
    \u{CAE}\u{CA4}\u{CCD}\u{CA4}\u{CC1}  \u{CAE}\u{CA4}\u{CCD}\u{CA4}\u{CC1}  \u{BC0F} , ani  ani \
    \u{60C} \u{62A}\u{655}\u{6C1}  \u{62A}\u{655}\u{6C1} , \u{924}\u{93F}  \u{924}\u{93F}  \u{FB} , \
    a\u{1E0D}e  a\u{1E0D}e , \u{911}\u{921}\u{93C}\u{947}  \u{911}\u{921}\u{93C}\u{947} , \u{B05}\
    \u{B21}\u{B3C}\u{B47}  \u{B05}\u{B21}\u{B3C}\u{B47} , \u{C2E}\u{C30}\u{C3F}\u{C2F}\u{C41}  \
    \u{C2E}\u{C30}\u{C3F}\u{C2F}\u{C41}  \u{436}\u{430}\u{43D}\u{430}  a(n)  \u{EC1}\u{EA5}\u{EB0}  \
    ir  un  \u{985}\u{9AE}\u{9B8}\u{9C1}\u{982}  \u{906}\u{923}\u{93F} , u  u  - \u{1014}\u{103E}\
    \u{1004}\u{1037}\u{103A}  \u{930} , \u{B13}  \u{B13}  \u{A05}\u{A24}\u{A47} , an  an \u{60C} \
    \u{627}\u{648}  \u{627}\u{648}  \u{219}i , \u{924}\u{925}\u{93E}  \u{924}\u{925}\u{93E}  \u{443}\
    \u{43E}\u{43D}\u{43D}\u{430} \u{60C} \u{6FD}  \u{6FD} \u{104A}  \u{101C}\u{1084}\u{1088} , \
    \u{DC3}\u{DC4}  \u{DC3}\u{DC4}  in  iyo  dhe , sareng  sareng  och  \u{718} \u{BAE}\u{BB1}\
    \u{BCD}\u{BB1}\u{BC1}\u{BAE}\u{BCD}  \u{432}\u{430}   \u{E41}\u{E25}\u{E30}\u{E41}\u{E25}\u{E30}\
    \u{1295}  we  mo  ve \u{60C} \u{627}\u{648}\u{631}  \u{627}\u{648}\u{631}  va  v\u{E0} , \u{915}\
    \u{928}\u{947}  \u{915}\u{928}\u{947}  \u{E0}ti asu\u{ED} \u{540C}\u{548C}\u{53CA}, ne- ne- of ,\
    \x20anaa  anaa  \u{12C8}\u{12ED}\u{121D}  \u{623}\u{648}  \u{9AC}\u{9BE}  o , yaxud  yaxud  \u{439}\
    \u{4D9}\u{43A}\u{438}  \u{446}\u{456}  \u{438}\u{43B}\u{438}  koo , \u{9AC}\u{9BE}  pe  ili , o \
    , \u{13A0}\u{13B4}\u{13F1}\u{13A9}  \u{13A0}\u{13B4}\u{13F1}\u{13A9}  nebo , \u{140A}\u{140D}\
    \u{1473}  \u{140A}\u{140D}\u{1473}  \u{435}  neu  eller  oder  abo  \u{3AE}  or  a\u{16D}  v\
    \u{F5}i  edo \u{60C} \u{6CC}\u{627}  \u{6CC}\u{627} \u{2E41} \u{1E925}\u{1E922}\u{1E944}\
    \u{1E92F}\u{1E935}\u{1E932}  \u{1E925}\u{1E922}\u{1E944}\u{1E92F}\u{1E935}\u{1E932}  tai , ella \
    \x20ella  ou  n\u{F3}  no , \u{A85}\u{AA5}\u{AB5}\u{ABE}  \u{A85}\u{AA5}\u{AB5}\u{ABE}  ko  \u{5D0}\
    \u{5D5}  \u{92F}\u{93E}  yaa  vagy  \u{56F}\u{561}\u{574} , atau  atau , ma \u{1ECD} b\u{1EE5}  \
    ma \u{1ECD} b\u{1EE5} \u{A140} e\u{F0}a \u{3001}\u{307E}\u{305F}\u{306F}\u{307E}\u{305F}\u{306F}\
    , utowo  utowo  \u{10D0}\u{10DC}  ket\u{169}m\u{1EF9}r , \u{43D}\u{435} \u{431}\u{43E}\u{43B}\
    \u{43C}\u{430}\u{441}\u{430}  \u{43D}\u{435}  \u{646}\u{6D5}  \u{17AC} , \u{C85}\u{CA5}\u{CB5}\
    \u{CBE}  \u{C85}\u{CA5}\u{CB5}\u{CBE}  \u{B610}\u{B294} , \u{935}\u{93E}  \u{935}\u{93E} , vo  v\
    o , aadt\u{1EBD}  aa\u{1E0D}\u{1EBD} , \u{906}\u{906}\u{924}\u{947}\u{901}\u{A0} \u{906}\u{906}\
    \u{924}\u{947}\u{901}\u{A0}, \u{B06}\u{B06}\u{B24}\u{B47}\u{B01}  \u{B06}\u{B06}\u{B24}\u{B47}\
    \u{B01} , \u{C32}\u{C47}\u{C26}\u{C3E}  \u{C32}\u{C47}\u{C26}\u{C3E}  \u{436}\u{435}  \u{EAB}\
    \u{EBC}\u{EB7}  ar  vai , \u{D05}\u{D32}\u{D4D}\u{D32}\u{D46}\u{D19}\u{D4D}\u{D15}\u{D3F}\u{D7D}\
    \x20 \u{D05}\u{D32}\u{D4D}\u{D32}\u{D46}\u{D19}\u{D4D}\u{D15}\u{D3F}\u{D7D}  \u{44D}\u{441}\u{432}\
    \u{44D}\u{43B} , \u{915}\u{93F}\u{902}\u{935}\u{93E}  \u{915}\u{93F}\u{902}\u{935}\u{93E}  \
    \u{101E}\u{102D}\u{102F}\u{1037}\u{1019}\u{101F}\u{102F}\u{1010}\u{103A}  \u{B15}\u{B3F}\u{B2E}\
    \u{B4D}\u{B2C}\u{B3E}  \u{A1C}\u{A3E}\u{A02}  \u{1ECD}  lub , \u{6CC}\u{627} , utaq  utaq  sau ,\
    \x20\u{64A}\u{627}  \u{64A}\u{627} \u{104A} \u{1081}\u{102D}\u{102F}\u{101D}\u{103A}  \u{1081}\
    \u{102D}\u{102F}\u{101D}\u{103A} , \u{DC4}\u{DDD}  \u{DC4}\u{DDD}  alebo  ali  ama  ose  au  \
    \u{710}\u{718}  \u{B85}\u{BB2}\u{BCD}\u{BB2}\u{BA4}\u{BC1} , \u{451}  \u{E2B}\u{E23}\u{E37}\
    \u{E2D}  \u{12C8}\u{12ED}  \u{FD}a-da , p\u{113}  p\u{113}  veya , \u{44F}\u{43A}\u{438}  \
    \u{44F}\u{43A}\u{438}  \u{430}\u{431}\u{43E} , or  yoki  ho\u{1EB7}c , tabi  t\u{E0}b\u{ED}  \
    \u{6216} \u{6216}\
";
static POOL_OFFS: [u16; 284] = [
    0, 0, 2, 6, 11, 15, 19, 27, 30, 41, 44, 49, 57, 61, 65, 69,
    80, 84, 96, 107, 110, 115, 119, 128, 136, 140, 151, 161, 168, 174, 178, 183,
    192, 200, 203, 210, 216, 224, 230, 235, 240, 244, 249, 255, 261, 265, 269, 278,
    284, 289, 293, 298, 302, 308, 311, 322, 327, 331, 334, 343, 351, 357, 362, 367,
    371, 377, 382, 387, 390, 396, 402, 407, 415, 420, 430, 433, 443, 454, 467, 485,
    502, 507, 513, 518, 528, 536, 545, 553, 557, 565, 572, 587, 601, 616, 630, 648,
    665, 675, 681, 692, 696, 700, 717, 728, 732, 735, 738, 754, 759, 765, 770, 781,
    786, 790, 798, 804, 809, 821, 832, 844, 850, 854, 858, 869, 878, 886, 890, 895,
    900, 909, 917, 922, 925, 948, 954, 955, 965, 974, 978, 982, 986, 990, 1000, 1008,
    1012, 1017, 1029, 1040, 1045, 1052, 1055, 1058, 1061, 1066, 1070, 1074, 1081, 1087, 1098, 1104,
    1112, 1115, 1123, 1130, 1140, 1146, 1154, 1159, 1168, 1172, 1177, 1181, 1196, 1210, 1216, 1228,
    1239, 1243, 1248, 1255, 1261, 1266, 1270, 1274, 1279, 1285, 1290, 1298, 1304, 1333, 1359, 1364,
    1371, 1377, 1381, 1386, 1390, 1405, 1419, 1423, 1429, 1437, 1442, 1448, 1456, 1463, 1469, 1483,
    1496, 1499, 1505, 1517, 1526, 1534, 1541, 1549, 1561, 1583, 1589, 1595, 1600, 1615, 1629, 1637,
    1646, 1654, 1659, 1663, 1673, 1683, 1702, 1720, 1738, 1755, 1770, 1784, 1790, 1801, 1805, 1810,
    1843, 1875, 1887, 1905, 1922, 1951, 1971, 1982, 1987, 1992, 1999, 2006, 2012, 2017, 2024, 2030,
    2050, 2067, 2076, 2084, 2091, 2096, 2101, 2106, 2110, 2116, 2136, 2141, 2155, 2163, 2171, 2177,
    2182, 2188, 2197, 2205, 2213, 2218, 2224, 2232, 2239, 2247, 2252, 2255,
];

/// `[middle, end_between, pair_between_or_same]` indices into `POOL`.
static AND_PATS: [[u16; 3]; 115] = [
    [1,2,SAME_AS_END], [1,3,4], [5,6,SAME_AS_END], [7,7,SAME_AS_END], [1,8,SAME_AS_END], [1,9,SAME_AS_END],
    [1,10,SAME_AS_END], [1,11,SAME_AS_END], [1,12,SAME_AS_END], [1,13,SAME_AS_END], [1,14,SAME_AS_END], [1,15,SAME_AS_END],
    [1,16,SAME_AS_END], [1,17,18], [1,19,SAME_AS_END], [1,20,21], [1,22,23], [1,24,SAME_AS_END],
    [1,1,25], [1,26,SAME_AS_END], [1,27,28], [1,29,SAME_AS_END], [1,30,SAME_AS_END], [1,31,32],
    [1,33,SAME_AS_END], [1,34,35], [1,36,SAME_AS_END], [1,37,38], [1,38,SAME_AS_END], [1,39,SAME_AS_END],
    [1,9,SAME_AS_END], [1,40,SAME_AS_END], [1,41,SAME_AS_END], [42,43,44], [45,46,47], [1,48,49],
    [1,50,29], [1,51,SAME_AS_END], [1,52,SAME_AS_END], [1,53,SAME_AS_END], [1,54,SAME_AS_END], [1,55,56],
    [1,57,SAME_AS_END], [1,58,59], [1,60,61], [1,62,SAME_AS_END], [1,63,SAME_AS_END], [1,64,65],
    [1,1,53], [1,66,14], [67,68,SAME_AS_END], [67,67,SAME_AS_END], [1,69,70], [1,71,SAME_AS_END],
    [1,72,SAME_AS_END], [1,1,73], [74,75,SAME_AS_END], [1,76,77], [1,78,79], [1,80,SAME_AS_END],
    [1,81,82], [74,83,84], [1,85,86], [1,87,SAME_AS_END], [1,88,89], [1,90,91],
    [1,92,93], [1,94,95], [1,96,SAME_AS_END], [1,97,SAME_AS_END], [1,1,98], [1,99,SAME_AS_END],
    [1,100,SAME_AS_END], [1,101,SAME_AS_END], [1,102,SAME_AS_END], [1,65,SAME_AS_END], [1,103,104], [105,106,SAME_AS_END],
    [1,107,SAME_AS_END], [1,108,109], [1,110,SAME_AS_END], [1,111,112], [74,113,114], [1,115,SAME_AS_END],
    [1,116,117], [1,118,SAME_AS_END], [74,119,120], [121,122,SAME_AS_END], [1,123,124], [1,33,24],
    [1,125,SAME_AS_END], [1,126,SAME_AS_END], [1,127,SAME_AS_END], [1,128,129], [1,130,SAME_AS_END], [131,131,SAME_AS_END],
    [1,132,SAME_AS_END], [1,95,SAME_AS_END], [1,1,133], [134,135,136], [5,137,SAME_AS_END], [1,138,SAME_AS_END],
    [139,139,SAME_AS_END], [1,140,SAME_AS_END], [1,1,SAME_AS_END], [74,141,142], [1,143,SAME_AS_END], [1,144,SAME_AS_END],
    [1,145,146], [1,1,147], [1,148,SAME_AS_END], [67,149,SAME_AS_END], [67,150,SAME_AS_END], [67,151,SAME_AS_END],
    [1,152,153],
];

static OR_PATS: [[u16; 3]; 106] = [
    [1,154,SAME_AS_END], [1,155,156], [5,157,SAME_AS_END], [158,158,SAME_AS_END], [1,159,SAME_AS_END], [1,160,SAME_AS_END],
    [1,161,162], [1,163,SAME_AS_END], [1,164,SAME_AS_END], [1,165,SAME_AS_END], [1,166,SAME_AS_END], [1,167,159],
    [1,168,SAME_AS_END], [1,169,SAME_AS_END], [1,170,160], [1,171,172], [1,173,SAME_AS_END], [1,174,175],
    [1,176,SAME_AS_END], [1,177,SAME_AS_END], [1,178,SAME_AS_END], [1,179,SAME_AS_END], [1,180,SAME_AS_END], [1,181,SAME_AS_END],
    [1,182,SAME_AS_END], [1,183,SAME_AS_END], [1,160,SAME_AS_END], [1,184,SAME_AS_END], [1,185,SAME_AS_END], [42,186,187],
    [45,188,189], [1,190,SAME_AS_END], [1,191,192], [1,193,SAME_AS_END], [1,194,SAME_AS_END], [1,195,SAME_AS_END],
    [1,196,197], [1,198,SAME_AS_END], [1,199,SAME_AS_END], [1,200,SAME_AS_END], [1,201,SAME_AS_END], [1,202,SAME_AS_END],
    [1,203,SAME_AS_END], [1,204,205], [1,206,207], [67,208,SAME_AS_END], [1,209,SAME_AS_END], [67,210,211],
    [1,212,213], [1,214,SAME_AS_END], [1,215,SAME_AS_END], [1,216,217], [74,218,SAME_AS_END], [1,219,SAME_AS_END],
    [1,220,221], [1,222,SAME_AS_END], [1,223,224], [1,225,226], [1,112,SAME_AS_END], [1,227,228],
    [1,229,230], [1,231,232], [1,233,234], [1,235,SAME_AS_END], [1,236,SAME_AS_END], [1,237,SAME_AS_END],
    [1,238,SAME_AS_END], [1,1,SAME_AS_END], [1,239,240], [1,1,241], [1,242,243], [105,244,SAME_AS_END],
    [1,245,SAME_AS_END], [1,246,SAME_AS_END], [1,247,SAME_AS_END], [1,248,SAME_AS_END], [1,249,182], [1,250,251],
    [1,104,SAME_AS_END], [1,252,SAME_AS_END], [1,253,254], [121,255,256], [1,257,258], [1,259,SAME_AS_END],
    [1,260,SAME_AS_END], [1,261,SAME_AS_END], [1,262,SAME_AS_END], [1,263,SAME_AS_END], [264,264,SAME_AS_END], [1,265,SAME_AS_END],
    [1,234,SAME_AS_END], [1,266,SAME_AS_END], [1,267,SAME_AS_END], [5,268,SAME_AS_END], [1,269,SAME_AS_END], [1,270,271],
    [1,272,SAME_AS_END], [1,273,274], [1,275,SAME_AS_END], [1,276,182], [74,186,187], [1,277,SAME_AS_END],
    [1,278,SAME_AS_END], [1,279,280], [67,281,SAME_AS_END], [67,282,SAME_AS_END],
];

const AND_KEYS: &[u8] = b"\
    afakamarasastazbabebgblobnbrbrxbsbs-Cyrlcacebchrcscswcvcydadedoidsbeeelenen-001en-CAeoeseteufaff\
    -Adlmfifilfofrfygagdglguhahehihi-Latnhrhsbhuhyiaidieigiiisitjajvkakeakgpkkkk-Arabkmknkokok-Latnk\
    sks-Devakukxvkxv-Devakxv-Oryakxv-Telukylbloltlvmaimkmnimrmsmtmynenlnoorpapcmplpsptrmrorusasahscs\
    cnsdshnsiskslsosqsrsr-Latnsusvswsyrtatetgthtitktotrttugukunduruzvecvixnryoyrlyueyue-Hanszhzh-HKz\
    h-Hantzh-MOzu\
";
static AND_OFFS: [u16; 148] = [
    0, 2, 4, 6, 8, 10, 13, 15, 17, 19, 21, 24, 26, 28, 31, 33,
    40, 42, 45, 48, 50, 53, 55, 57, 59, 61, 64, 67, 69, 71, 73, 79,
    84, 86, 88, 90, 92, 94, 101, 103, 106, 108, 110, 112, 114, 116, 118, 120,
    122, 124, 126, 133, 135, 138, 140, 142, 144, 146, 148, 150, 152, 154, 156, 158,
    160, 162, 165, 168, 170, 177, 179, 181, 183, 191, 193, 200, 202, 205, 213, 221,
    229, 231, 233, 235, 237, 239, 242, 244, 247, 249, 251, 253, 255, 257, 259, 261,
    263, 265, 268, 270, 272, 274, 276, 278, 280, 282, 285, 287, 290, 292, 295, 297,
    299, 301, 303, 305, 307, 314, 316, 318, 320, 323, 325, 327, 329, 331, 333, 335,
    337, 339, 341, 343, 345, 348, 350, 352, 355, 357, 360, 362, 365, 368, 376, 378,
    383, 390, 395, 397,
];
const AND_VALS: [u8; 147] = [
    0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 9, 14, 15, 16, 17,
    18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 28, 29, 30, 31, 32, 33, 34, 31, 35,
    36, 37, 0, 38, 38, 39, 40, 41, 42, 43, 44, 14, 24, 45, 46, 39, 47, 48, 49, 50,
    21, 39, 51, 52, 53, 14, 54, 55, 56, 57, 58, 59, 60, 61, 62, 63, 64, 65, 66, 67,
    68, 69, 70, 71, 72, 43, 9, 73, 74, 75, 76, 77, 78, 0, 21, 79, 80, 81, 14, 82,
    39, 39, 83, 9, 84, 85, 39, 39, 86, 87, 88, 89, 90, 91, 92, 9, 14, 93, 94, 10,
    95, 96, 97, 98, 99, 100, 101, 102, 103, 7, 27, 8, 104, 105, 106, 39, 107, 108, 109, 110,
    111, 111, 112, 113, 112, 113, 114,
];

const OR_KEYS: &[u8] = b"\
    afakamarasastazbabebgblobnbrbscacebchrcscswcvcydadedsbelen-001en-CAeoeseteufaff-Adlmfifilfofrgag\
    dglguhahehihi-Latnhrhsbhuhyiaidigiiisitjajvkakeakgpkkkk-Arabkmknkokokkok-Latnkukxvkxv-Devakxv-Or\
    yakxv-Telukyloltlvmimkmlmnmrmsmynenlnoorpapcmplpsptqurmroruscscnsdshnsiskslsosqsrsr-Latnsvswsyrt\
    atetgthtitktotrttukunduruzvecvixnryoyrlyueyue-Hanszhzh-Hant\
";
static OR_OFFS: [u16; 133] = [
    0, 2, 4, 6, 8, 10, 13, 15, 17, 19, 21, 24, 26, 28, 30, 32,
    35, 38, 40, 43, 45, 47, 49, 51, 54, 56, 62, 67, 69, 71, 73, 75,
    77, 84, 86, 89, 91, 93, 95, 97, 99, 101, 103, 105, 107, 114, 116, 119,
    121, 123, 125, 127, 129, 131, 133, 135, 137, 139, 141, 144, 147, 149, 156, 158,
    160, 162, 165, 173, 175, 178, 186, 194, 202, 204, 206, 208, 210, 212, 214, 216,
    218, 220, 222, 224, 226, 228, 230, 232, 234, 237, 239, 241, 243, 245, 247, 249,
    251, 253, 256, 258, 261, 263, 265, 267, 269, 271, 273, 280, 282, 284, 287, 289,
    291, 293, 295, 297, 299, 301, 303, 305, 307, 310, 312, 314, 317, 319, 322, 324,
    327, 330, 338, 340, 347,
];
const OR_VALS: [u8; 132] = [
    0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 5, 14, 15, 16, 17, 18,
    19, 20, 21, 22, 23, 24, 24, 25, 26, 27, 28, 29, 30, 31, 14, 32, 33, 34, 35, 33,
    36, 37, 38, 39, 40, 13, 22, 41, 42, 5, 43, 44, 45, 46, 5, 47, 48, 49, 5, 50,
    51, 52, 53, 54, 55, 56, 57, 58, 59, 60, 61, 62, 63, 64, 65, 66, 67, 9, 68, 69,
    70, 43, 71, 56, 0, 20, 72, 73, 74, 75, 76, 33, 77, 78, 79, 9, 5, 5, 80, 81,
    82, 83, 84, 85, 86, 9, 13, 20, 87, 88, 89, 90, 91, 92, 93, 94, 95, 96, 97, 98,
    99, 100, 101, 14, 102, 39, 103, 78, 104, 104, 105, 105,
];

pub(super) fn resolve_and(locale: &LocaleId) -> u8 {
    let mut found = None;
    locale.for_each_fallback(|tag| {
        if found.is_none() {
            found = lookup_packed(AND_KEYS, &AND_OFFS, &AND_VALS, tag.as_bytes());
        }
    });
    found.unwrap_or(ROOT_AND)
}

pub(super) fn resolve_or(locale: &LocaleId) -> u8 {
    let mut found = None;
    locale.for_each_fallback(|tag| {
        if found.is_none() {
            found = lookup_packed(OR_KEYS, &OR_OFFS, &OR_VALS, tag.as_bytes());
        }
    });
    found.unwrap_or(ROOT_OR)
}

#[inline]
fn pool_str(idx: u16) -> &'static str {
    let i = usize::from(idx);
    &POOL[usize::from(POOL_OFFS[i])..usize::from(POOL_OFFS[i + 1])]
}

fn end_after(is_or: bool, pat: u8) -> &'static str {
    match (is_or, pat) {
        (false, 100) => "\u{1295}",
        (true, 67) => " r\u{101}nei",
        (true, 69) => " \u{437}\u{44D}\u{440}\u{433}\u{438}\u{439}\u{43D} \u{430}\u{43B}\u{44C} \u{43D}\u{44D}\u{433}",
        _ => "",
    }
}

/// Spanish `y` -> `e` before `i` / `hi` (except `hia` / `hie` diphthongs), matching CLDR/ICU4X.
fn es_and_e(next: &str) -> bool {
    let mut b = next.bytes();
    match b.next() {
        Some(b'i' | b'I') => true,
        Some(b'h' | b'H') if matches!(b.next(), Some(b'i' | b'I')) => {
            !matches!(b.next(), Some(b'a' | b'A' | b'e' | b'E'))
        }
        _ => false,
    }
}

/// Spanish `o` -> `u` before `o` / `ho` / `8*` / `11(.?ddd)*(,d*)?`, matching CLDR/ICU4X.
fn es_or_u(next: &str) -> bool {
    match next.as_bytes() {
        [b'o' | b'O' | b'8', ..] => true,
        [b'h' | b'H', b'o' | b'O', ..] => true,
        [b'1', b'1', rest @ ..] => {
            let mut rest: &[u8] = rest;
            loop {
                if let [b'.', d1, d2, d3, tail @ ..] = rest
                    && d1.is_ascii_digit()
                    && d2.is_ascii_digit()
                    && d3.is_ascii_digit()
                {
                    rest = tail;
                } else if let [d1, d2, d3, tail @ ..] = rest
                    && d1.is_ascii_digit()
                    && d2.is_ascii_digit()
                    && d3.is_ascii_digit()
                {
                    rest = tail;
                } else {
                    break;
                }
            }
            if let Some(after_comma) = rest.strip_prefix(b",") {
                rest = after_comma
                    .iter()
                    .position(|b| !b.is_ascii_digit())
                    .map_or(&[], |i| &after_comma[i..]);
            }
            !matches!(rest.first(), Some(b'0'..=b'9' | b'.' | b','))
        }
        _ => false,
    }
}

/// Hebrew ` \u{05D5}` -> ` \u{05D5}\u{2011}` before non-Hebrew-script leading characters.
fn he_and_hyphen(next: &str) -> bool {
    next.chars().next().is_some_and(|ch| {
        !matches!(
            ch,
            '\u{0591}'..='\u{05C7}'
                | '\u{05D0}'..='\u{05EA}'
                | '\u{05EF}'..='\u{05F4}'
                | '\u{FB1D}'..='\u{FB36}'
                | '\u{FB38}'..='\u{FB3C}'
                | '\u{FB3E}'
                | '\u{FB40}'..='\u{FB41}'
                | '\u{FB43}'..='\u{FB44}'
                | '\u{FB46}'..='\u{FB4F}'
        )
    })
}

fn end_joiner(is_or: bool, pat: u8, default: u16, next: &str) -> &'static str {
    if !is_or && pat == ES_AND_PAT && es_and_e(next) {
        " e "
    } else if !is_or && pat == HE_AND_PAT && he_and_hyphen(next) {
        " \u{05D5}\u{2011}"
    } else if is_or && pat == ES_OR_PAT && es_or_u(next) {
        " u "
    } else {
        pool_str(default)
    }
}

pub(super) fn format_list<'a>(
    is_or: bool,
    pat: u8,
    items: impl Iterator<Item = &'a str>,
) -> String {
    let mut it = items;
    let Some(first) = it.next() else {
        return String::new();
    };
    let Some(second) = it.next() else {
        return first.to_owned();
    };
    let rec = if is_or {
        OR_PATS[usize::from(pat)]
    } else {
        AND_PATS[usize::from(pat)]
    };
    let Some(third) = it.next() else {
        let pair_idx = if rec[2] == SAME_AS_END { rec[1] } else { rec[2] };
        let after = if rec[2] == SAME_AS_END { end_after(is_or, pat) } else { "" };
        let join = end_joiner(is_or, pat, pair_idx, second);
        let mut out = String::with_capacity(first.len() + join.len() + second.len() + after.len());
        out.push_str(first);
        out.push_str(join);
        out.push_str(second);
        out.push_str(after);
        return out;
    };
    let mid = pool_str(rec[0]);
    let mut out = String::from(first);
    out.push_str(mid);
    out.push_str(second);
    let mut prev = third;
    for next in it {
        out.push_str(mid);
        out.push_str(prev);
        prev = next;
    }
    out.push_str(end_joiner(is_or, pat, rec[1], prev));
    out.push_str(prev);
    out.push_str(end_after(is_or, pat));
    out
}
