// @generated -- DO NOT EDIT BY HAND.
// SPDX-License-Identifier: Unicode-3.0
//
// UNICODE LICENSE V3 -- COPYRIGHT AND PERMISSION NOTICE
// Copyright © 1991-2025 Unicode, Inc. All rights reserved.
// Derived from Unicode CLDR (likelySubtags extended tables) (https://www.unicode.org/license.txt).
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
//! Full CLDR likely-subtags lookup (common + extended, 7787 entries across 178 scripts)
//! and UTS #35 Add Likely Subtags expansion.

#![forbid(unsafe_code)]

use core::cmp::Ordering;

use super::lang_subtags::{L_COUNT, L_DATA, L_PAIR_REGION, L_PAIR_SCRIPT};
use super::{Lang, Region, Script};

/// Default `und` fallback subtags (`en-Latn-US`) per UTS #35.
const UND_LANG: [u8; 3] = *b"en\0";
const UND_SCRIPT: [u8; 4] = *b"Latn";
const UND_REGION: [u8; 3] = *b"US\0";

static SCRIPTS: [[u8; 4]; 178] = [
    *b"Adlm", *b"Aghb", *b"Ahom", *b"Arab", *b"Armi", *b"Armn", *b"Avst", *b"Bali", *b"Bamu", *b"Bass", *b"Batk", *b"Beng",
    *b"Berf", *b"Bhks", *b"Bopo", *b"Brah", *b"Brai", *b"Bugi", *b"Buhd", *b"Cakm", *b"Cans", *b"Cari", *b"Cham", *b"Cher",
    *b"Chrs", *b"Copt", *b"Cpmn", *b"Cprt", *b"Cyrl", *b"Deva", *b"Diak", *b"Dogr", *b"Dupl", *b"Egyp", *b"Elba", *b"Elym",
    *b"Ethi", *b"Gara", *b"Geor", *b"Glag", *b"Gong", *b"Gonm", *b"Goth", *b"Gran", *b"Grek", *b"Gujr", *b"Gukh", *b"Guru",
    *b"Hanb", *b"Hang", *b"Hani", *b"Hano", *b"Hans", *b"Hant", *b"Hatr", *b"Hebr", *b"Hira", *b"Hluw", *b"Hmng", *b"Hmnp",
    *b"Hung", *b"Ital", *b"Jamo", *b"Java", *b"Jpan", *b"Kali", *b"Kana", *b"Kawi", *b"Khar", *b"Khmr", *b"Khoj", *b"Kits",
    *b"Knda", *b"Kore", *b"Krai", *b"Kthi", *b"Lana", *b"Laoo", *b"Latf", *b"Latg", *b"Latn", *b"Lepc", *b"Limb", *b"Lina",
    *b"Linb", *b"Lisu", *b"Lyci", *b"Lydi", *b"Mahj", *b"Maka", *b"Mand", *b"Mani", *b"Marc", *b"Medf", *b"Mend", *b"Merc",
    *b"Mero", *b"Mlym", *b"Modi", *b"Mong", *b"Mroo", *b"Mtei", *b"Mult", *b"Mymr", *b"Nagm", *b"Nand", *b"Narb", *b"Nbat",
    *b"Newa", *b"Nkoo", *b"Ogam", *b"Olck", *b"Onao", *b"Orkh", *b"Orya", *b"Osge", *b"Osma", *b"Ougr", *b"Palm", *b"Pauc",
    *b"Perm", *b"Phag", *b"Phli", *b"Phlp", *b"Phnx", *b"Plrd", *b"Prti", *b"Rjng", *b"Rohg", *b"Runr", *b"Samr", *b"Sarb",
    *b"Saur", *b"Sgnw", *b"Shaw", *b"Shrd", *b"Sidd", *b"Sidt", *b"Sind", *b"Sinh", *b"Sogd", *b"Sogo", *b"Sora", *b"Soyo",
    *b"Sund", *b"Sunu", *b"Sylo", *b"Syrc", *b"Tagb", *b"Takr", *b"Tale", *b"Talu", *b"Taml", *b"Tang", *b"Tavt", *b"Tayo",
    *b"Telu", *b"Tfng", *b"Tglg", *b"Thaa", *b"Thai", *b"Tibt", *b"Tirh", *b"Tnsa", *b"Todr", *b"Tols", *b"Toto", *b"Tutg",
    *b"Ugar", *b"Vaii", *b"Vith", *b"Wara", *b"Wcho", *b"Xpeo", *b"Xsux", *b"Yezi", *b"Yiii", *b"Zanb",
];

const LS_KEYS: [u32; 43] = [
    0x45150, 0x64336, 0x6436b, 0x64376, 0x74003, 0x8304a, 0xea027, 0x15c086, 0x18c000, 0x202b35, 0x21ca3a, 0x2d6003,
    0x2ea003, 0x2ea01c, 0x2ea0af, 0x2f2003, 0x2f2050, 0x312652, 0x335a26, 0x342e6d, 0x34b950, 0x35c063, 0x382e35, 0x402003,
    0x402c7b, 0x41201d, 0x412067, 0x41208b, 0x4120a0, 0x41d41c, 0x41d450, 0x4c801d, 0x4c8046, 0x4c808a, 0x4e9596, 0x50e003,
    0x54e01c, 0x55d21d, 0x574003, 0x66a534, 0x69000e, 0x690030, 0x690035,
];
const LS_REGION: [u16; 43] = [
    512, 225, 249, 493, 226, 222, 33, 158, 170, 517, 287, 66, 225, 13, 161, 66, 512, 222, 161, 170,
    482, 66, 517, 401, 66, 222, 325, 297, 502, 463, 512, 222, 222, 222, 66, 401, 286, 354, 6, 66,
    517, 517, 517,
];

const LR_KEYS: [u32; 60] = [
    0x4510200, 0x74000e1, 0x74000e2, 0x74001cf, 0x20200041, 0x202001d8, 0x202b0205, 0x2d600006, 0x2d600042, 0x2d6000e2,
    0x2d600146, 0x2ea0000d, 0x2ea0001a, 0x2ea000a1, 0x2ea000e1, 0x2ea000e2, 0x2ea00120, 0x2ea001fb, 0x2f200042, 0x2f200200,
    0x335a00a1, 0x34b901e2, 0x35c00042, 0x36600037, 0x382e0147, 0x382e0205, 0x40200191, 0x412000de, 0x41200129, 0x41200145,
    0x412001f6, 0x41d401cf, 0x41d40200, 0x4c8000de, 0x4e40013d, 0x4e4001c9, 0x4e400200, 0x4e950042, 0x50e00191, 0x54e0011e,
    0x54e00146, 0x55d20162, 0x57400006, 0x57400042, 0x66a50042, 0x69000015, 0x69000028, 0x6900009e, 0x690000a2, 0x690000c1,
    0x690000d4, 0x69000147, 0x69000187, 0x6900018c, 0x6900018e, 0x690001e6, 0x690001f6, 0x69000205, 0x6900021b, 0x69000230,
];
const LR_SCRIPT: [u8; 60] = [
    80, 3, 3, 28, 3, 3, 53, 3, 3, 3, 3, 28, 28, 28, 3, 3, 3, 28, 3, 80, 38, 80, 99, 3,
    53, 53, 3, 29, 139, 103, 160, 28, 80, 29, 80, 80, 80, 150, 3, 28, 28, 29, 3, 28, 52, 53, 53, 53,
    53, 53, 53, 53, 53, 53, 53, 53, 53, 53, 53, 53,
];

static SR_KEYS: [u32; 109] = [
    0x30006, 0x3001a, 0x30028, 0x30037, 0x30042, 0x3009e, 0x300d4, 0x300de, 0x300e2, 0x3010c,
    0x30145, 0x30146, 0x3014d, 0x30159, 0x30191, 0x301f6, 0x301f8, 0x30200, 0x30284, 0x1c0006,
    0x1c000c, 0x1c001a, 0x1c001b, 0x1c0021, 0x1c00a1, 0x1c00ae, 0x1c00e2, 0x1c010b, 0x1c013c, 0x1c013d,
    0x1c0143, 0x1c0146, 0x1c01c9, 0x1c01cd, 0x1c01df, 0x1c01f8, 0x1c0200, 0x1c0209, 0x1c0222, 0x1c0261,
    0x1d002e, 0x1d008c, 0x1d014d, 0x1d0162, 0x1d0191, 0x24007a, 0x2c0200, 0x350035, 0x350042, 0x3701d9,
    0x370209, 0x37021b, 0x3b0015, 0x3b0094, 0x3b00a2, 0x3b011f, 0x3b0145, 0x3b01e6, 0x3b01f6, 0x4c0145,
    0x500005, 0x500006, 0x50000d, 0x50001e, 0x500021, 0x50002e, 0x500037, 0x500042, 0x50004d, 0x500068,
    0x50006f, 0x50007a, 0x50007c, 0x5000ae, 0x5000c1, 0x5000dc, 0x5000de, 0x5000e1, 0x5000e2, 0x5000f9,
    0x500111, 0x50011e, 0x500120, 0x500129, 0x500139, 0x500143, 0x500145, 0x500147, 0x50014a, 0x50014e,
    0x500162, 0x500191, 0x5001cf, 0x5001d8, 0x5001e7, 0x5001ed, 0x5001f2, 0x5001f6, 0x5001fc, 0x500205,
    0x500209, 0x500275, 0x6700de, 0x6701f6, 0x6d0144, 0xa00042, 0xa0010c, 0xa0011f, 0xa1002e,
];
const SR_LANG: [u16; 109] = [
    0x1820, 0x740, 0x3660, 0x3660, 0x54e0, 0x5640, 0x3660, 0x5640, 0x1820, 0xd41, 0x4907, 0x2d60, 0x5640, 0x2020, 0x5640, 0x34c1,
    0x1820, 0x603, 0x4ee2, 0x2c21, 0x3560, 0x740, 0x4e40, 0x8e0, 0x440, 0x3560, 0x2c21, 0x2f20, 0x5560, 0x4e40, 0x3560, 0x35c0,
    0x8e0, 0x4e40, 0x5560, 0x50e0, 0x2c44, 0x5560, 0x5740, 0x4e40, 0x38a0, 0x2126, 0x90f, 0x38a0, 0xa96, 0x5120, 0x8f8, 0x66a5,
    0x66a5, 0x6520, 0x6520, 0x6520, 0x21ca, 0x21ca, 0x21ca, 0x21ca, 0x21ca, 0x21ca, 0x21ca, 0x4e95, 0x15c0, 0x5160, 0x2ea0, 0x15c0,
    0x15c0, 0x15c0, 0x15c0, 0x6820, 0x5240, 0x1a40, 0x15c0, 0x15c0, 0x15c0, 0x15c0, 0x15c0, 0x15c0, 0x15c0, 0x15c0, 0x5160, 0x15c0,
    0x1a40, 0x15c0, 0x15c0, 0x15c0, 0x1a40, 0x4e20, 0x2c23, 0x15c0, 0x1a40, 0x15c0, 0x15c0, 0x15c0, 0x2e4c, 0x15c0, 0x15c0, 0x2ea0,
    0x1a40, 0x15c0, 0x1a40, 0x5256, 0x4180, 0x15c0, 0x2d14, 0x35d7, 0x9a0, 0x3070, 0x2c94, 0x2c94, 0x1340,
];

const S_KEYS: [u8; 175] = [
    0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23,
    24, 25, 26, 27, 28, 29, 30, 31, 32, 33, 34, 35, 36, 37, 38, 39, 40, 41, 42, 43, 44, 45, 46, 47,
    48, 49, 50, 51, 52, 53, 54, 55, 56, 57, 58, 59, 60, 61, 62, 63, 64, 65, 66, 67, 68, 69, 70, 71,
    72, 73, 74, 75, 76, 77, 81, 82, 83, 84, 85, 86, 87, 88, 89, 90, 91, 92, 93, 94, 95, 96, 97, 98,
    99, 100, 101, 102, 103, 104, 105, 106, 107, 108, 109, 110, 111, 112, 113, 114, 115, 116, 117, 118, 119, 120, 121, 122,
    123, 124, 125, 126, 127, 128, 129, 130, 131, 132, 133, 134, 135, 136, 137, 138, 139, 140, 141, 142, 143, 144, 145, 146,
    147, 148, 149, 150, 151, 152, 153, 154, 155, 156, 157, 158, 159, 160, 161, 162, 163, 164, 165, 166, 167, 168, 169, 170,
    171, 172, 173, 174, 175, 176, 177,
];
static S_LANG: [u16; 175] = [
    0x18c0, 0x6027, 0x50f, 0x640, 0x643, 0x2320, 0x4a0, 0x82e, 0x838, 0xa71, 0x843, 0x9c0, 0x6827, 0x4c20, 0x6900, 0x4161,
    0x1a40, 0xaa7, 0x975, 0xc70, 0x26a0, 0x6072, 0xd4d, 0xd12, 0x606f, 0xdf0, 0x55c4, 0x1479, 0x4aa0, 0x2120, 0x12c0, 0x11e9,
    0x1a40, 0x14f9, 0x4e20, 0x643, 0x5a0, 0x5de0, 0x2c20, 0xea0, 0x5e67, 0x1667, 0x1df4, 0x4c20, 0x1580, 0x1ea0, 0x1ed2, 0x4020,
    0x6900, 0x2de0, 0x6900, 0x21ce, 0x6900, 0x6900, 0x643, 0x20a0, 0x2820, 0x2195, 0x21ca, 0x36f7, 0x22a0, 0x1694, 0x2de0, 0x2ac0,
    0x2820, 0x1579, 0x2820, 0x2c37, 0x40e4, 0x2da0, 0x4c80, 0x6974, 0x2dc0, 0x2de0, 0x830, 0x90f, 0x39e4, 0x31e0, 0x30b0, 0x3126,
    0x3022, 0x1db9, 0x3133, 0x6183, 0x6184, 0x2120, 0x342b, 0x373a, 0x61ae, 0x9e0, 0x11a6, 0x34ae, 0x61b2, 0x61b2, 0x3580, 0x3640,
    0x35c0, 0x364f, 0x35c9, 0x4d72, 0x3720, 0x55d2, 0x4c20, 0x61c1, 0x643, 0x38b7, 0x342e, 0x4ce1, 0x4c34, 0x55d2, 0x3e8b, 0x3e40,
    0x3e61, 0x4de0, 0x3ea9, 0x643, 0xe84, 0x2ec0, 0x3348, 0x402c, 0x402c, 0x410e, 0x21a4, 0x6212, 0x48aa, 0x4907, 0x39ee, 0x4db0,
    0x6261, 0x4c3a, 0x665, 0x15c0, 0x4c20, 0x4c20, 0x6264, 0x4c80, 0x4d20, 0x4de7, 0x4de7, 0x4e42, 0xda7, 0x4ea0, 0x4eba, 0x4f2c,
    0x4f32, 0x5057, 0x11e9, 0x5084, 0x2d02, 0x5020, 0x5307, 0x994, 0x532a, 0x50a0, 0x68e8, 0x192c, 0x12c0, 0x5100, 0x9e0, 0x3429,
    0x3a74, 0x4e20, 0x2e55, 0x530f, 0x4c20, 0x54e1, 0x5829, 0x4e20, 0x21e3, 0x39d0, 0x40af, 0x56b, 0x2ea0, 0x2520, 0xda7,
];
static S_REGION: [u16; 175] = [
    170, 26, 222, 111, 226, 13, 226, 212, 65, 304, 212, 30, 472, 222, 517, 222, 148, 212, 398, 30,
    53, 512, 560, 539, 546, 111, 77, 77, 463, 222, 334, 222, 148, 111, 12, 226, 124, 482, 161, 33,
    222, 222, 521, 222, 174, 222, 354, 222, 517, 278, 66, 398, 66, 517, 225, 220, 250, 512, 287, 539,
    203, 228, 278, 212, 250, 325, 250, 212, 401, 268, 222, 66, 222, 278, 222, 222, 502, 287, 222, 222,
    174, 174, 66, 512, 512, 222, 212, 226, 66, 66, 345, 480, 472, 472, 222, 222, 66, 30, 222, 401,
    325, 222, 222, 469, 249, 354, 170, 213, 222, 222, 326, 222, 539, 483, 66, 493, 325, 463, 66, 226,
    66, 288, 66, 226, 212, 325, 473, 220, 629, 222, 539, 158, 222, 222, 512, 222, 297, 546, 546, 222,
    326, 212, 354, 30, 225, 398, 222, 66, 66, 222, 66, 560, 560, 222, 313, 398, 334, 502, 66, 222,
    222, 12, 222, 222, 222, 493, 304, 12, 222, 222, 226, 225, 161, 66, 326,
];

static R_KEYS: [u16; 193] = [
    4, 5, 6, 12, 13, 15, 18, 19, 20, 23, 24, 26, 27, 30, 31, 32, 33, 34,
    35, 36, 38, 40, 41, 43, 44, 46, 48, 51, 55, 56, 58, 59, 60, 61, 64, 65,
    66, 67, 70, 73, 74, 75, 77, 78, 83, 88, 89, 93, 104, 105, 107, 109, 111, 112,
    122, 123, 124, 139, 145, 148, 157, 161, 162, 164, 168, 170, 172, 173, 174, 176, 179, 193,
    196, 200, 202, 203, 211, 212, 220, 222, 225, 226, 227, 228, 249, 250, 265, 267, 268, 273,
    276, 278, 283, 286, 287, 288, 295, 297, 305, 306, 307, 308, 311, 313, 315, 316, 317, 318,
    319, 323, 324, 325, 326, 327, 329, 330, 332, 333, 334, 336, 337, 338, 339, 341, 343, 347,
    350, 353, 354, 377, 391, 395, 396, 397, 398, 401, 402, 403, 408, 409, 410, 413, 415, 417,
    447, 457, 461, 463, 465, 469, 471, 472, 473, 477, 478, 479, 481, 482, 483, 486, 487, 488,
    490, 493, 498, 500, 501, 502, 504, 505, 506, 507, 508, 509, 512, 516, 517, 520, 521, 527,
    545, 546, 547, 551, 560, 567, 578, 591, 609, 629, 644, 673, 1096,
];
static R_LANG: [u16; 193] = [
    0xc20, 0x640, 0x1820, 0x4e20, 0x2320, 0x4280, 0x1660, 0x4da0, 0x10a0, 0x3980, 0x4ec0, 0x740, 0xa60, 0x9c0, 0x3980, 0x1a40,
    0x8e0, 0x640, 0x49c0, 0x1a40, 0x1a40, 0x3660, 0x1660, 0x4030, 0x4280, 0x1340, 0x39e0, 0x4aa0, 0x3660, 0x1a40, 0x4ce0, 0x1a40,
    0x10a0, 0x1a40, 0x1660, 0x1a40, 0x6900, 0x1660, 0x1660, 0x1660, 0x4280, 0x4030, 0x1580, 0xe60, 0x10a0, 0x1a40, 0x1020, 0x1660,
    0x640, 0x1660, 0x1660, 0x1680, 0x640, 0x640, 0x5120, 0x1660, 0x5a0, 0x1920, 0x19e0, 0x1a40, 0x1a40, 0x2c20, 0x1a40, 0x560,
    0x2d80, 0x1a40, 0x1a40, 0x1660, 0x1580, 0x1660, 0x4280, 0x6900, 0x1660, 0x2240, 0x2280, 0x22a0, 0x1660, 0x2480, 0x20a0, 0x2120,
    0x640, 0x1820, 0x2660, 0x2680, 0x640, 0x2820, 0x4ee0, 0x2f20, 0x2da0, 0x640, 0x2de0, 0x2de0, 0x640, 0x4aa0, 0x31e0, 0x640,
    0x10a0, 0x4d20, 0x4e80, 0x3280, 0x1a40, 0x32c0, 0x640, 0x640, 0x1a40, 0x49e0, 0x4e40, 0x1a40, 0x34e0, 0x3560, 0x9a0, 0x3720,
    0x35c0, 0x6900, 0x1a40, 0x640, 0x3680, 0x1a40, 0x12c0, 0x1660, 0x3660, 0x4280, 0x4c0, 0x1a40, 0x2020, 0x1660, 0x3980, 0x3840,
    0x38a0, 0x640, 0x1660, 0x1660, 0x1a40, 0x5209, 0x192c, 0x5640, 0x4180, 0x1a40, 0x1660, 0x640, 0x4280, 0x4035, 0x1dc0, 0x640,
    0x1a40, 0x49e0, 0x4e40, 0x4aa0, 0x4ae0, 0x640, 0x1a40, 0x640, 0x4ec0, 0x4d80, 0x3840, 0x4d60, 0x2680, 0x5de0, 0x4de0, 0x3980,
    0x640, 0x4280, 0x1660, 0x640, 0x640, 0x1a40, 0x1a40, 0x5100, 0x50e0, 0x516c, 0x4280, 0x5160, 0x640, 0x51e0, 0x5240, 0x52cc,
    0x6900, 0x4ee0, 0x5560, 0x4ee0, 0x1660, 0x5740, 0x2680, 0x1660, 0x5920, 0x920, 0x1a40, 0x4da0, 0x4e20, 0x640, 0x1a40, 0x4dc0,
    0x1660,
];
const R_SCRIPT: [u8; 193] = [
    80, 3, 3, 80, 5, 80, 80, 80, 80, 80, 80, 80, 80, 11, 80, 80, 28, 3, 80, 80, 80, 80, 80, 80,
    80, 161, 80, 28, 3, 80, 80, 80, 80, 80, 80, 80, 52, 80, 80, 80, 80, 80, 44, 80, 80, 80, 80, 80,
    3, 80, 80, 80, 3, 3, 36, 80, 36, 80, 80, 80, 80, 38, 80, 80, 80, 80, 80, 80, 44, 80, 80, 53,
    80, 80, 80, 80, 80, 80, 55, 29, 3, 3, 80, 80, 3, 64, 80, 28, 69, 3, 73, 73, 3, 28, 77, 3,
    80, 139, 80, 80, 80, 80, 3, 3, 80, 80, 80, 80, 80, 28, 80, 103, 28, 53, 80, 3, 80, 80, 159, 80,
    80, 80, 80, 80, 80, 80, 80, 80, 29, 3, 80, 80, 80, 80, 80, 3, 80, 80, 80, 3, 80, 80, 80, 3,
    80, 80, 28, 28, 80, 3, 80, 3, 80, 80, 80, 80, 80, 80, 80, 80, 3, 80, 80, 3, 3, 80, 80, 160,
    28, 80, 80, 80, 3, 80, 80, 80, 53, 80, 28, 80, 80, 80, 80, 80, 80, 80, 80, 80, 80, 3, 80, 80,
    80,
];

fn pack_lang(lang: &Lang) -> Option<u16> {
    let b = lang.as_str().as_bytes();
    if !(2..=3).contains(&b.len()) {
        return None;
    }
    let c0 = b[0].checked_sub(b'a')?;
    let c1 = b[1].checked_sub(b'a')?;
    let c2 = match b.get(2) {
        Some(&c) => c.checked_sub(b'a')? + 1,
        None => 0,
    };
    if c0 >= 26 || c1 >= 26 || c2 > 26 {
        return None;
    }
    Some((u16::from(c0 + 1) << 10) | (u16::from(c1 + 1) << 5) | u16::from(c2))
}

fn unpack_lang(v: u16) -> Lang {
    let c0 = b'a' + (((v >> 10) & 0x1F) as u8 - 1);
    let c1 = b'a' + (((v >> 5) & 0x1F) as u8 - 1);
    let c2 = (v & 0x1F) as u8;
    if c2 == 0 {
        Lang::from_short([c0, c1, 0])
    } else {
        Lang::from_short([c0, c1, b'a' + (c2 - 1)])
    }
}

fn pack_script(script: Script) -> Option<u8> {
    SCRIPTS.binary_search(&script.0).ok().map(|i| i as u8)
}

fn pack_region(region: Region) -> Option<u16> {
    let b = region.as_bytes();
    if b.len() == 2 && b[0].is_ascii_uppercase() && b[1].is_ascii_uppercase() {
        Some(1 + u16::from(b[0] - b'A') * 26 + u16::from(b[1] - b'A'))
    } else if b.len() == 3 && b.iter().all(u8::is_ascii_digit) {
        Some(677 + u16::from(b[0] - b'0') * 100 + u16::from(b[1] - b'0') * 10 + u16::from(b[2] - b'0'))
    } else {
        None
    }
}

fn unpack_region(v: u16) -> Region {
    if v <= 676 {
        let idx = v - 1;
        Region::from_bytes([b'A' + (idx / 26) as u8, b'A' + (idx % 26) as u8, 0])
    } else {
        let n = v - 677;
        Region::from_bytes([
            b'0' + (n / 100) as u8,
            b'0' + ((n / 10) % 10) as u8,
            b'0' + (n % 10) as u8,
        ])
    }
}

pub(super) fn get_l(lang: &Lang) -> Option<(Script, Region)> {
    let needle = pack_lang(lang)?;
    let mut lo = 0usize;
    let mut hi = L_COUNT;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let off = mid * 3;
        let w = (u32::from(L_DATA[off]) << 16)
            | (u32::from(L_DATA[off + 1]) << 8)
            | u32::from(L_DATA[off + 2]);
        let key = (w >> 9) as u16;
        match key.cmp(&needle) {
            Ordering::Less => lo = mid + 1,
            Ordering::Greater => hi = mid,
            Ordering::Equal => {
                let pair = (w & 0x1FF) as usize;
                let s = Script(SCRIPTS[usize::from(L_PAIR_SCRIPT[pair])]);
                let r = unpack_region(L_PAIR_REGION[pair]);
                return Some((s, r));
            }
        }
    }
    None
}

pub(super) fn get_lr(lang: &Lang, region: Region) -> Option<Script> {
    let k = (u32::from(pack_lang(lang)?) << 16) | u32::from(pack_region(region)?);
    let i = LR_KEYS.binary_search(&k).ok()?;
    Some(Script(SCRIPTS[usize::from(LR_SCRIPT[i])]))
}

fn get_ls(lang: &Lang, script: Script) -> Option<Region> {
    let k = (u32::from(pack_lang(lang)?) << 8) | u32::from(pack_script(script)?);
    let i = LS_KEYS.binary_search(&k).ok()?;
    Some(unpack_region(LS_REGION[i]))
}

fn get_sr(script: Script, region: Region) -> Option<Lang> {
    let k = (u32::from(pack_script(script)?) << 16) | u32::from(pack_region(region)?);
    let i = SR_KEYS.binary_search(&k).ok()?;
    Some(unpack_lang(SR_LANG[i]))
}

fn get_s(script: Script) -> Option<(Lang, Region)> {
    let k = pack_script(script)?;
    let i = S_KEYS.binary_search(&k).ok()?;
    Some((unpack_lang(S_LANG[i]), unpack_region(S_REGION[i])))
}

fn get_r(region: Region) -> Option<(Lang, Script)> {
    let k = pack_region(region)?;
    let i = R_KEYS.binary_search(&k).ok()?;
    Some((unpack_lang(R_LANG[i]), Script(SCRIPTS[usize::from(R_SCRIPT[i])])))
}

/// Applies the UTS #35 Add Likely Subtags algorithm, matching CLDR `maximize`.
pub(super) fn maximize(
    lang: Lang,
    mut script: Option<Script>,
    mut region: Option<Region>,
) -> (Lang, Option<Script>, Option<Region>) {
    if script == Some(Script(*b"Zzzz")) {
        script = None;
    }
    if region == Some(Region::from_bytes(*b"ZZ\0")) {
        region = None;
    }
    let is_und = lang.as_str() == "und";
    if !is_und && script.is_some() && region.is_some() {
        return (lang, script, region);
    }
    if !is_und {
        if let Some(r) = region
            && let Some(s) = get_lr(&lang, r)
        {
            return (lang, Some(s), Some(r));
        }
        if let Some(s) = script
            && let Some(r) = get_ls(&lang, s)
        {
            return (lang, Some(s), Some(r));
        }
        if let Some((s, r)) = get_l(&lang) {
            return (lang, script.or(Some(s)), region.or(Some(r)));
        }
        return (lang, script, region);
    }
    let und_l = Lang::from_short(UND_LANG);
    let und_s = Script(UND_SCRIPT);
    let und_r = Region::from_bytes(UND_REGION);
    if let Some(s) = script {
        if let Some(r) = region
            && let Some(l) = get_sr(s, r).or_else(|| (s == und_s && r == und_r).then_some(und_l))
        {
            return (l, Some(s), Some(r));
        }
        if let Some((l, r)) = get_s(s).or_else(|| (s == und_s).then_some((und_l, und_r))) {
            return (l, Some(s), region.or(Some(r)));
        }
    }
    if let Some(r) = region
        && let Some((l, s)) = get_r(r).or_else(|| (r == und_r).then_some((und_l, und_s)))
    {
        return (l, script.or(Some(s)), Some(r));
    }
    (lang, script, region)
}
