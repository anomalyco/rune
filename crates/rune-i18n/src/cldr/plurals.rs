// @generated -- DO NOT EDIT BY HAND.
// SPDX-License-Identifier: Unicode-3.0
//
// UNICODE LICENSE V3 -- COPYRIGHT AND PERMISSION NOTICE
// Copyright © 1991-2025 Unicode, Inc. All rights reserved.
// Derived from Unicode CLDR (cardinal and ordinal plural rules) (https://www.unicode.org/license.txt).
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
//! Compact CLDR cardinal (114 locales, 34 rules) and ordinal (38 locales, 24 rules) plural engine.

#![forbid(unsafe_code)]

use super::{LocaleId, lookup_packed};
use crate::{Decimal, PluralCategory};

pub(super) const ROOT_CARD: u8 = 33;
pub(super) const ROOT_ORD: u8 = 23;

const CARD_KEYS: &[u8] = b"\
    afakamarasastazbebgbhoblobnbrbrxbscacebchrcscswcvcydadedoidsbeeeleneoeseteufafifilfofrfygagdglgu\
    hahehihrhsbhuhyiaieisitkakkknkokkok-Latnkskukylblijltlvmkmlmnmrmtnenlnonsoomorpapcmplpsptpt-PTrm\
    rorusatscscnsdsiskslsosqsrstsvswsyrtatetitktntrugukunduruzvecxhzu\
";
const CARD_OFFS: [u16; 115] = [
    0, 2, 4, 6, 8, 10, 13, 15, 17, 19, 22, 25, 27, 29, 32, 34,
    36, 39, 42, 44, 47, 49, 51, 53, 55, 58, 61, 63, 65, 67, 69, 71,
    73, 75, 77, 79, 82, 84, 86, 88, 90, 92, 94, 96, 98, 100, 102, 104,
    107, 109, 111, 113, 115, 117, 119, 121, 123, 125, 128, 136, 138, 140, 142, 144,
    147, 149, 151, 153, 155, 157, 159, 161, 163, 165, 167, 170, 172, 174, 176, 179,
    181, 183, 185, 190, 192, 194, 196, 199, 201, 204, 206, 208, 210, 212, 214, 216,
    218, 220, 222, 224, 227, 229, 231, 233, 235, 237, 239, 241, 243, 246, 248, 250,
    253, 255, 257,
];
const CARD_VALS: [u8; 114] = [
    0, 1, 2, 3, 2, 4, 0, 5, 0, 1, 6, 2, 7, 0, 8, 9, 10, 0, 11, 1,
    6, 12, 13, 4, 2, 14, 0, 0, 4, 0, 15, 4, 0, 2, 4, 10, 0, 16, 4, 17,
    18, 4, 2, 0, 19, 2, 8, 14, 0, 20, 4, 4, 21, 9, 0, 0, 2, 2, 2, 0,
    0, 0, 0, 4, 22, 23, 24, 0, 0, 0, 25, 0, 4, 0, 1, 0, 0, 1, 2, 26,
    0, 27, 9, 0, 28, 29, 30, 4, 9, 0, 31, 11, 32, 0, 0, 8, 0, 4, 4, 0,
    0, 0, 1, 0, 0, 0, 0, 29, 33, 4, 0, 9, 0, 2,
];

const ORD_KEYS: &[u8] = b"asazbeblobncacyenfilfrgagdguhihuhyitkakkkokkok-Latnlijlomkmrmsneorroscscnsqsvtkukundvecvi";
const ORD_OFFS: [u16; 39] = [
    0, 2, 4, 6, 9, 11, 13, 15, 17, 20, 22, 24, 26, 28, 30, 32,
    34, 36, 38, 40, 43, 51, 54, 56, 58, 60, 62, 64, 66, 68, 70, 73,
    75, 77, 79, 81, 84, 87, 89,
];
const ORD_VALS: [u8; 38] = [
    0, 1, 2, 3, 0, 4, 5, 6, 7, 7, 7, 8, 9, 9, 10, 7, 11, 12, 13, 14,
    14, 15, 7, 16, 14, 7, 17, 18, 7, 11, 15, 19, 20, 21, 22, 23, 11, 7,
];

/// UTS #35 plural operands preserving exact congruences for arbitrary-length decimals.
#[derive(Clone, Copy)]
pub(super) struct Operands {
    i: u64,
    v: u64,
    w: u64,
    f: u64,
    t: u64,
}

impl Operands {
    #[inline]
    pub(super) const fn from_u64(n: u64) -> Self {
        Self { i: n, v: 0, w: 0, f: 0, t: 0 }
    }

    pub(super) fn from_decimal(value: &Decimal) -> Self {
        let (_, unsigned) = value.split_sign();
        let (raw_int, raw_frac) = unsigned.split_once('.').unwrap_or((unsigned, ""));
        let int_sig = raw_int.trim_start_matches('0');
        let i = if int_sig.is_empty() {
            0
        } else if int_sig.len() <= 19 {
            int_sig.parse::<u64>().unwrap_or(0)
        } else {
            // Preserve non-zero, > 1000, and exact modulo up to 1_000_000 (largest CLDR modulus).
            let tail = int_sig[int_sig.len() - 6..].parse::<u64>().unwrap_or(0);
            1_000_000 + tail
        };
        let v = raw_frac.len() as u64;
        let no_trailing = raw_frac.trim_end_matches('0');
        let w = no_trailing.len() as u64;
        let f = reduce_frac_digits(raw_frac);
        let t = reduce_frac_digits(no_trailing);
        Self { i, v, w, f, t }
    }
}

fn reduce_frac_digits(digits: &str) -> u64 {
    let sig = digits.trim_start_matches('0');
    if sig.is_empty() {
        0
    } else if sig.len() <= 19 {
        sig.parse::<u64>().unwrap_or(0)
    } else {
        // Largest CLDR direct/modulo test on f and t is % 100 (and != 0, == 1).
        let tail = sig[sig.len() - 2..].parse::<u64>().unwrap_or(0);
        1_000 + tail
    }
}

pub(super) fn resolve_cardinal(locale: &LocaleId) -> u8 {
    let mut found = None;
    locale.for_each_plural_fallback(|tag| {
        if found.is_none() {
            found = lookup_packed(CARD_KEYS, &CARD_OFFS, &CARD_VALS, tag.as_bytes());
        }
    });
    found.unwrap_or(ROOT_CARD)
}

pub(super) fn resolve_ordinal(locale: &LocaleId) -> u8 {
    let mut found = None;
    locale.for_each_plural_fallback(|tag| {
        if found.is_none() {
            found = lookup_packed(ORD_KEYS, &ORD_OFFS, &ORD_VALS, tag.as_bytes());
        }
    });
    found.unwrap_or(ROOT_ORD)
}

#[allow(clippy::nonminimal_bool)]
pub(super) fn eval_cardinal(rule: u8, o: Operands) -> PluralCategory {
    match rule {
        0 if o.w == 0 && o.i == 1 => PluralCategory::One,
        1 if o.w == 0 && matches!(o.i, 0..=1) => PluralCategory::One,
        2 if o.i == 0 || (o.w == 0 && o.i == 1) => PluralCategory::One,
        3 => {
            if o.w == 0 && o.i == 0 { return PluralCategory::Zero; }
            if o.w == 0 && o.i == 1 { return PluralCategory::One; }
            if o.w == 0 && o.i == 2 { return PluralCategory::Two; }
            if o.w == 0 && matches!(o.i % 100, 3..=10) { return PluralCategory::Few; }
            if o.w == 0 && matches!(o.i % 100, 11..=99) { return PluralCategory::Many; }
            PluralCategory::Other
        }
        4 if o.i == 1 && o.v == 0 => PluralCategory::One,
        5 => {
            if (o.w == 0 && o.i % 10 == 1) && (o.w != 0 || o.i % 100 != 11) { return PluralCategory::One; }
            if (o.w == 0 && matches!(o.i % 10, 2..=4)) && (o.w != 0 || !matches!(o.i % 100, 12..=14)) { return PluralCategory::Few; }
            if (o.w == 0 && o.i % 10 == 0) || (o.w == 0 && matches!(o.i % 10, 5..=9)) || (o.w == 0 && matches!(o.i % 100, 11..=14)) { return PluralCategory::Many; }
            PluralCategory::Other
        }
        6 => {
            if o.w == 0 && o.i == 0 { return PluralCategory::Zero; }
            if o.w == 0 && o.i == 1 { return PluralCategory::One; }
            PluralCategory::Other
        }
        7 => {
            if (o.w == 0 && o.i % 10 == 1) && (o.w != 0 || !matches!(o.i % 100, 11 | 71 | 91)) { return PluralCategory::One; }
            if (o.w == 0 && o.i % 10 == 2) && (o.w != 0 || !matches!(o.i % 100, 12 | 72 | 92)) { return PluralCategory::Two; }
            if (o.w == 0 && matches!(o.i % 10, 3..=4 | 9)) && (o.w != 0 || !matches!(o.i % 100, 10..=19 | 70..=79 | 90..=99)) { return PluralCategory::Few; }
            if (o.w != 0 || o.i != 0) && (o.w == 0 && o.i % 1000000 == 0) { return PluralCategory::Many; }
            PluralCategory::Other
        }
        8 => {
            if o.v == 0 && o.i % 10 == 1 && o.i % 100 != 11 || o.f % 10 == 1 && o.f % 100 != 11 { return PluralCategory::One; }
            if o.v == 0 && matches!(o.i % 10, 2..=4) && !matches!(o.i % 100, 12..=14) || matches!(o.f % 10, 2..=4) && !matches!(o.f % 100, 12..=14) { return PluralCategory::Few; }
            PluralCategory::Other
        }
        9 => {
            if o.i == 1 && o.v == 0 { return PluralCategory::One; }
            if o.i != 0 && o.i % 1000000 == 0 && o.v == 0 { return PluralCategory::Many; }
            PluralCategory::Other
        }
        10 if o.v == 0 && matches!(o.i, 1..=3) || o.v == 0 && !matches!(o.i % 10, 4 | 6 | 9) || o.v != 0 && !matches!(o.f % 10, 4 | 6 | 9) => PluralCategory::One,
        11 => {
            if o.i == 1 && o.v == 0 { return PluralCategory::One; }
            if matches!(o.i, 2..=4) && o.v == 0 { return PluralCategory::Few; }
            if o.v != 0 { return PluralCategory::Many; }
            PluralCategory::Other
        }
        12 => {
            if o.w == 0 && o.i == 0 { return PluralCategory::Zero; }
            if o.w == 0 && o.i == 1 { return PluralCategory::One; }
            if o.w == 0 && o.i == 2 { return PluralCategory::Two; }
            if o.w == 0 && o.i == 3 { return PluralCategory::Few; }
            if o.w == 0 && o.i == 6 { return PluralCategory::Many; }
            PluralCategory::Other
        }
        13 if (o.w == 0 && o.i == 1) || o.t != 0 && matches!(o.i, 0 | 1) => PluralCategory::One,
        14 => {
            if o.v == 0 && o.i % 100 == 1 || o.f % 100 == 1 { return PluralCategory::One; }
            if o.v == 0 && o.i % 100 == 2 || o.f % 100 == 2 { return PluralCategory::Two; }
            if o.v == 0 && matches!(o.i % 100, 3..=4) || matches!(o.f % 100, 3..=4) { return PluralCategory::Few; }
            PluralCategory::Other
        }
        15 => {
            if o.w == 0 && o.i == 1 { return PluralCategory::One; }
            if o.i != 0 && o.i % 1000000 == 0 && o.v == 0 { return PluralCategory::Many; }
            PluralCategory::Other
        }
        16 => {
            if matches!(o.i, 0 | 1) { return PluralCategory::One; }
            if o.i != 0 && o.i % 1000000 == 0 && o.v == 0 { return PluralCategory::Many; }
            PluralCategory::Other
        }
        17 => {
            if o.w == 0 && o.i == 1 { return PluralCategory::One; }
            if o.w == 0 && o.i == 2 { return PluralCategory::Two; }
            if o.w == 0 && matches!(o.i, 3..=6) { return PluralCategory::Few; }
            if o.w == 0 && matches!(o.i, 7..=10) { return PluralCategory::Many; }
            PluralCategory::Other
        }
        18 => {
            if o.w == 0 && matches!(o.i, 1 | 11) { return PluralCategory::One; }
            if o.w == 0 && matches!(o.i, 2 | 12) { return PluralCategory::Two; }
            if o.w == 0 && matches!(o.i, 3..=10 | 13..=19) { return PluralCategory::Few; }
            PluralCategory::Other
        }
        19 => {
            if o.i == 1 && o.v == 0 || o.i == 0 && o.v != 0 { return PluralCategory::One; }
            if o.i == 2 && o.v == 0 { return PluralCategory::Two; }
            PluralCategory::Other
        }
        20 if matches!(o.i, 0 | 1) => PluralCategory::One,
        21 if o.t == 0 && o.i % 10 == 1 && o.i % 100 != 11 || o.t % 10 == 1 && o.t % 100 != 11 => PluralCategory::One,
        22 => {
            if (o.w == 0 && o.i % 10 == 1) && (o.w != 0 || !matches!(o.i % 100, 11..=19)) { return PluralCategory::One; }
            if (o.w == 0 && matches!(o.i % 10, 2..=9)) && (o.w != 0 || !matches!(o.i % 100, 11..=19)) { return PluralCategory::Few; }
            if o.f != 0 { return PluralCategory::Many; }
            PluralCategory::Other
        }
        23 => {
            if (o.w == 0 && o.i % 10 == 0) || (o.w == 0 && matches!(o.i % 100, 11..=19)) || o.v == 2 && matches!(o.f % 100, 11..=19) { return PluralCategory::Zero; }
            if (o.w == 0 && o.i % 10 == 1) && (o.w != 0 || o.i % 100 != 11) || o.v == 2 && o.f % 10 == 1 && o.f % 100 != 11 || o.v != 2 && o.f % 10 == 1 { return PluralCategory::One; }
            PluralCategory::Other
        }
        24 if o.v == 0 && o.i % 10 == 1 && o.i % 100 != 11 || o.f % 10 == 1 && o.f % 100 != 11 => PluralCategory::One,
        25 => {
            if o.w == 0 && o.i == 1 { return PluralCategory::One; }
            if o.w == 0 && o.i == 2 { return PluralCategory::Two; }
            if (o.w == 0 && o.i == 0) || (o.w == 0 && matches!(o.i % 100, 3..=10)) { return PluralCategory::Few; }
            if o.w == 0 && matches!(o.i % 100, 11..=19) { return PluralCategory::Many; }
            PluralCategory::Other
        }
        26 => {
            if o.i == 1 && o.v == 0 { return PluralCategory::One; }
            if o.v == 0 && matches!(o.i % 10, 2..=4) && !matches!(o.i % 100, 12..=14) { return PluralCategory::Few; }
            if o.v == 0 && o.i != 1 && matches!(o.i % 10, 0..=1) || o.v == 0 && matches!(o.i % 10, 5..=9) || o.v == 0 && matches!(o.i % 100, 12..=14) { return PluralCategory::Many; }
            PluralCategory::Other
        }
        27 => {
            if matches!(o.i, 0..=1) { return PluralCategory::One; }
            if o.i != 0 && o.i % 1000000 == 0 && o.v == 0 { return PluralCategory::Many; }
            PluralCategory::Other
        }
        28 => {
            if o.i == 1 && o.v == 0 { return PluralCategory::One; }
            if o.v != 0 || (o.w == 0 && o.i == 0) || (o.w != 0 || o.i != 1) && (o.w == 0 && matches!(o.i % 100, 1..=19)) { return PluralCategory::Few; }
            PluralCategory::Other
        }
        29 => {
            if o.v == 0 && o.i % 10 == 1 && o.i % 100 != 11 { return PluralCategory::One; }
            if o.v == 0 && matches!(o.i % 10, 2..=4) && !matches!(o.i % 100, 12..=14) { return PluralCategory::Few; }
            if o.v == 0 && o.i % 10 == 0 || o.v == 0 && matches!(o.i % 10, 5..=9) || o.v == 0 && matches!(o.i % 100, 11..=14) { return PluralCategory::Many; }
            PluralCategory::Other
        }
        30 => {
            if o.w == 0 && o.i == 1 { return PluralCategory::One; }
            if o.w == 0 && o.i == 2 { return PluralCategory::Two; }
            PluralCategory::Other
        }
        31 if (o.w == 0 && matches!(o.i, 0 | 1)) || o.i == 0 && o.f == 1 => PluralCategory::One,
        32 => {
            if o.v == 0 && o.i % 100 == 1 { return PluralCategory::One; }
            if o.v == 0 && o.i % 100 == 2 { return PluralCategory::Two; }
            if o.v == 0 && matches!(o.i % 100, 3..=4) || o.v != 0 { return PluralCategory::Few; }
            PluralCategory::Other
        }
        _ => PluralCategory::Other,
    }
}

#[allow(clippy::nonminimal_bool)]
pub(super) fn eval_ordinal(rule: u8, o: Operands) -> PluralCategory {
    match rule {
        0 => {
            if o.w == 0 && matches!(o.i, 1 | 5 | 7..=10) { return PluralCategory::One; }
            if o.w == 0 && matches!(o.i, 2 | 3) { return PluralCategory::Two; }
            if o.w == 0 && o.i == 4 { return PluralCategory::Few; }
            if o.w == 0 && o.i == 6 { return PluralCategory::Many; }
            PluralCategory::Other
        }
        1 => {
            if matches!(o.i % 10, 1 | 2 | 5 | 7 | 8) || matches!(o.i % 100, 20 | 50 | 70 | 80) { return PluralCategory::One; }
            if matches!(o.i % 10, 3 | 4) || matches!(o.i % 1000, 100 | 200 | 300 | 400 | 500 | 600 | 700 | 800 | 900) { return PluralCategory::Few; }
            if o.i == 0 || o.i % 10 == 6 || matches!(o.i % 100, 40 | 60 | 90) { return PluralCategory::Many; }
            PluralCategory::Other
        }
        2 if (o.w == 0 && matches!(o.i % 10, 2 | 3)) && (o.w != 0 || !matches!(o.i % 100, 12 | 13)) => PluralCategory::Few,
        3 => {
            if o.i == 0 { return PluralCategory::Zero; }
            if o.i == 1 { return PluralCategory::One; }
            if matches!(o.i, 2..=6) { return PluralCategory::Few; }
            PluralCategory::Other
        }
        4 => {
            if o.w == 0 && matches!(o.i, 1 | 3) { return PluralCategory::One; }
            if o.w == 0 && o.i == 2 { return PluralCategory::Two; }
            if o.w == 0 && o.i == 4 { return PluralCategory::Few; }
            PluralCategory::Other
        }
        5 => {
            if o.w == 0 && matches!(o.i, 0 | 7..=9) { return PluralCategory::Zero; }
            if o.w == 0 && o.i == 1 { return PluralCategory::One; }
            if o.w == 0 && o.i == 2 { return PluralCategory::Two; }
            if o.w == 0 && matches!(o.i, 3 | 4) { return PluralCategory::Few; }
            if o.w == 0 && matches!(o.i, 5 | 6) { return PluralCategory::Many; }
            PluralCategory::Other
        }
        6 => {
            if (o.w == 0 && o.i % 10 == 1) && (o.w != 0 || o.i % 100 != 11) { return PluralCategory::One; }
            if (o.w == 0 && o.i % 10 == 2) && (o.w != 0 || o.i % 100 != 12) { return PluralCategory::Two; }
            if (o.w == 0 && o.i % 10 == 3) && (o.w != 0 || o.i % 100 != 13) { return PluralCategory::Few; }
            PluralCategory::Other
        }
        7 if o.w == 0 && o.i == 1 => PluralCategory::One,
        8 => {
            if o.w == 0 && matches!(o.i, 1 | 11) { return PluralCategory::One; }
            if o.w == 0 && matches!(o.i, 2 | 12) { return PluralCategory::Two; }
            if o.w == 0 && matches!(o.i, 3 | 13) { return PluralCategory::Few; }
            PluralCategory::Other
        }
        9 => {
            if o.w == 0 && o.i == 1 { return PluralCategory::One; }
            if o.w == 0 && matches!(o.i, 2 | 3) { return PluralCategory::Two; }
            if o.w == 0 && o.i == 4 { return PluralCategory::Few; }
            if o.w == 0 && o.i == 6 { return PluralCategory::Many; }
            PluralCategory::Other
        }
        10 if o.w == 0 && matches!(o.i, 1 | 5) => PluralCategory::One,
        11 if o.w == 0 && matches!(o.i, 11 | 8 | 80 | 800) => PluralCategory::Many,
        12 => {
            if o.i == 1 { return PluralCategory::One; }
            if o.i == 0 || matches!(o.i % 100, 2..=20 | 40 | 60 | 80) { return PluralCategory::Many; }
            PluralCategory::Other
        }
        13 if (o.w == 0 && o.i % 10 == 6) || (o.w == 0 && o.i % 10 == 9) || (o.w == 0 && o.i % 10 == 0) && (o.w != 0 || o.i != 0) => PluralCategory::Many,
        14 => {
            if o.w == 0 && o.i == 1 { return PluralCategory::One; }
            if o.w == 0 && matches!(o.i, 2 | 3) { return PluralCategory::Two; }
            if o.w == 0 && o.i == 4 { return PluralCategory::Few; }
            PluralCategory::Other
        }
        15 if o.w == 0 && matches!(o.i, 11 | 8 | 80..=89 | 800..=899) => PluralCategory::Many,
        16 => {
            if o.i % 10 == 1 && o.i % 100 != 11 { return PluralCategory::One; }
            if o.i % 10 == 2 && o.i % 100 != 12 { return PluralCategory::Two; }
            if matches!(o.i % 10, 7 | 8) && !matches!(o.i % 100, 17 | 18) { return PluralCategory::Many; }
            PluralCategory::Other
        }
        17 if o.w == 0 && matches!(o.i, 1..=4) => PluralCategory::One,
        18 => {
            if o.w == 0 && matches!(o.i, 1 | 5 | 7..=9) { return PluralCategory::One; }
            if o.w == 0 && matches!(o.i, 2 | 3) { return PluralCategory::Two; }
            if o.w == 0 && o.i == 4 { return PluralCategory::Few; }
            if o.w == 0 && o.i == 6 { return PluralCategory::Many; }
            PluralCategory::Other
        }
        19 => {
            if o.w == 0 && o.i == 1 { return PluralCategory::One; }
            if (o.w == 0 && o.i % 10 == 4) && (o.w != 0 || o.i % 100 != 14) { return PluralCategory::Many; }
            PluralCategory::Other
        }
        20 if (o.w == 0 && matches!(o.i % 10, 1 | 2)) && (o.w != 0 || !matches!(o.i % 100, 11 | 12)) => PluralCategory::One,
        21 if (o.w == 0 && matches!(o.i % 10, 6 | 9)) || (o.w == 0 && o.i == 10) => PluralCategory::Few,
        22 if (o.w == 0 && o.i % 10 == 3) && (o.w != 0 || o.i % 100 != 13) => PluralCategory::Few,
        _ => PluralCategory::Other,
    }
}
