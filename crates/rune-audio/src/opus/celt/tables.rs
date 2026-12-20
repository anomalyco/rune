//! RFC 6716 §4.3 standard 48 kHz CELT mode tables and constants.
//!
//! All tables below are the normative 48 kHz, 120-sample-overlap, 21-band CELT mode constants
//! defined by RFC 6716 (`mode48000_960_120` from the Opus reference implementation):
//!
//! Copyright 2001-2023 Xiph.Org, Skype Limited, Octasic, Jean-Marc Valin, Timothy B. Terriberry,
//! CSIRO, Gregory Maxwell, Mark Borgerding, Erik de Castro Lopo, Mozilla, Amazon.
//!
//! Redistribution and use in source and binary forms, with or without modification, are permitted
//! provided that the following conditions are met:
//! 1. Redistributions of source code must retain the above copyright notice, this list of
//!    conditions and the following disclaimer.
//! 2. Redistributions in binary form must reproduce the above copyright notice, this list of
//!    conditions and the following disclaimer in the documentation and/or other materials provided
//!    with the distribution.
//! 3. Neither the name of Internet Society, IETF or IETF Trust, nor the names of specific
//!    contributors, may be used to endorse or promote products derived from this software without
//!    specific prior written permission.
//!
//! THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS "AS IS" AND ANY EXPRESS OR
//! IMPLIED WARRANTIES, INCLUDING, BUT NOT LIMITED TO, THE IMPLIED WARRANTIES OF MERCHANTABILITY
//! AND FITNESS FOR A PARTICULAR PURPOSE ARE DISCLAIMED. IN NO EVENT SHALL THE COPYRIGHT OWNER OR
//! CONTRIBUTORS BE LIABLE FOR ANY DIRECT, INDIRECT, INCIDENTAL, SPECIAL, EXEMPLARY, OR
//! CONSEQUENTIAL DAMAGES (INCLUDING, BUT NOT LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS OR
//! SERVICES; LOSS OF USE, DATA, OR PROFITS; OR BUSINESS INTERRUPTION) HOWEVER CAUSED AND ON ANY
//! THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY, OR TORT (INCLUDING NEGLIGENCE OR
//! OTHERWISE) ARISING IN ANY WAY OUT OF THE USE OF THIS SOFTWARE, EVEN IF ADVISED OF THE
//! POSSIBILITY OF SUCH DAMAGE.

pub(super) const SHORT_MDCT_SIZE: usize = 120;
pub(super) const MAX_LM: usize = 3;
pub(super) const MAX_BAND_SIZE: usize = (100 - 78) << MAX_LM;
pub(super) const BITALLOC_SIZE: usize = 11;
pub(super) const CELT_MAX_PULSES: usize = 128;
pub(super) const LOG_MAX_PSEUDO: usize = 6;
pub(super) const MAX_FINE_BITS: i32 = 8;
pub(super) const FINE_OFFSET: i32 = 21;
pub(super) const QTHETA_OFFSET: i32 = 4;
pub(super) const QTHETA_OFFSET_TWOPHASE: i32 = 16;

pub(super) const SPREAD_NONE: usize = 0;
pub(super) const SPREAD_NORMAL: usize = 2;
pub(super) const SPREAD_AGGRESSIVE: usize = 3;

pub(super) const COMBFILTER_MINPERIOD: usize = 15;
pub(super) const COMBFILTER_MAXPERIOD: usize = 1_024;
pub(super) const PREEMPH_COEF: f32 = 27_853.0 / 32_768.0;
pub(super) const INV_SIG_SCALE: f32 = 1.0 / 32_768.0;
pub(super) const EPSILON: f32 = 1e-15;
pub(super) const VERY_SMALL: f32 = 1e-30;

/// Pseudo-critical band boundaries in 2.5 ms MDCT bins (RFC 6716 Table 55).
pub const E_BANDS: [usize; 22] = [
    0, 1, 2, 3, 4, 5, 6, 7, 8, 10, 12, 14, 16, 20, 24, 28, 34, 40, 48, 60, 78, 100,
];

/// Mean coarse log-energy per band in Q0 (quantized in Q4, RFC 6716 Table 57).
pub(super) const E_MEANS: [f32; 21] = [
    6.437500, 6.250000, 5.750000, 5.312500, 5.062500, 4.812500, 4.500000, 4.375000, 4.875000,
    4.687500, 4.562500, 4.437500, 4.875000, 4.625000, 4.312500, 4.500000, 4.375000, 4.625000,
    4.750000, 4.437500, 3.750000,
];

/// Conservative fractional `log2` of each band's 2.5 ms width in 1/8-bit units (`BITRES = 3`).
pub(super) const LOG_N: [i32; 21] = [
    0, 0, 0, 0, 0, 0, 0, 0, 8, 8, 8, 8, 16, 16, 16, 21, 21, 24, 29, 34, 36,
];

/// Temporal coarse-energy prediction coefficients for `LM = 0..=3` (Q15 / 32768).
pub(super) const PRED_COEF: [f32; 4] = [
    29_440.0 / 32_768.0,
    26_112.0 / 32_768.0,
    21_248.0 / 32_768.0,
    16_384.0 / 32_768.0,
];

/// Inter-frame frequency coarse-energy prediction coefficients for `LM = 0..=3`.
pub(super) const BETA_COEF: [f32; 4] = [
    30_147.0 / 32_768.0,
    22_282.0 / 32_768.0,
    12_124.0 / 32_768.0,
    6_554.0 / 32_768.0,
];

/// Intra-frame frequency coarse-energy prediction coefficient.
pub(super) const BETA_INTRA: f32 = 4_915.0 / 32_768.0;

/// Bit-allocation template matrix (11 rows × 21 bands, units of 1/32 bit/sample).
pub(super) static BAND_ALLOCATION: [i32; 231] = [
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 90, 80, 75, 69, 63, 56, 49, 40,
    34, 29, 20, 18, 10, 0, 0, 0, 0, 0, 0, 0, 0, 110, 100, 90, 84, 78, 71, 65, 58, 51, 45, 39, 32,
    26, 20, 12, 0, 0, 0, 0, 0, 0, 118, 110, 103, 93, 86, 80, 75, 70, 65, 59, 53, 47, 40, 31, 23,
    15, 4, 0, 0, 0, 0, 126, 119, 112, 104, 95, 89, 83, 78, 72, 66, 60, 54, 47, 39, 32, 25, 17, 12,
    1, 0, 0, 134, 127, 120, 114, 103, 97, 91, 85, 78, 72, 66, 60, 54, 47, 41, 35, 29, 23, 16, 10,
    1, 144, 137, 130, 124, 113, 107, 101, 95, 88, 82, 76, 70, 64, 57, 51, 45, 39, 33, 26, 15, 1,
    152, 145, 138, 132, 123, 117, 111, 105, 98, 92, 86, 80, 74, 67, 61, 55, 49, 43, 36, 20, 1, 162,
    155, 148, 142, 133, 127, 121, 115, 108, 102, 96, 90, 84, 77, 71, 65, 59, 53, 46, 30, 1, 172,
    165, 158, 152, 143, 137, 131, 125, 118, 112, 106, 100, 94, 87, 81, 75, 69, 63, 56, 45, 20, 200,
    200, 200, 200, 200, 200, 200, 200, 198, 193, 188, 183, 178, 173, 168, 163, 158, 153, 148, 129,
    104,
];

/// Coarse-energy Laplace PDF parameters `[lm][intra][2 * band + {0: p0_q8, 1: decay_q8}]`.
pub static E_PROB_MODEL: [[[u8; 42]; 2]; 4] = [
    [
        [
            72, 127, 65, 129, 66, 128, 65, 128, 64, 128, 62, 128, 64, 128, 64, 128, 92, 78, 92, 79,
            92, 78, 90, 79, 116, 41, 115, 40, 114, 40, 132, 26, 132, 26, 145, 17, 161, 12, 176, 10,
            177, 11,
        ],
        [
            24, 179, 48, 138, 54, 135, 54, 132, 53, 134, 56, 133, 55, 132, 55, 132, 61, 114, 70,
            96, 74, 88, 75, 88, 87, 74, 89, 66, 91, 67, 100, 59, 108, 50, 120, 40, 122, 37, 97, 43,
            78, 50,
        ],
    ],
    [
        [
            83, 78, 84, 81, 88, 75, 86, 74, 87, 71, 90, 73, 93, 74, 93, 74, 109, 40, 114, 36, 117,
            34, 117, 34, 143, 17, 145, 18, 146, 19, 162, 12, 165, 10, 178, 7, 189, 6, 190, 8, 177,
            9,
        ],
        [
            23, 178, 54, 115, 63, 102, 66, 98, 69, 99, 74, 89, 71, 91, 73, 91, 78, 89, 86, 80, 92,
            66, 93, 64, 102, 59, 103, 60, 104, 60, 117, 52, 123, 44, 138, 35, 133, 31, 97, 38, 77,
            45,
        ],
    ],
    [
        [
            61, 90, 93, 60, 105, 42, 107, 41, 110, 45, 116, 38, 113, 38, 112, 38, 124, 26, 132, 27,
            136, 19, 140, 20, 155, 14, 159, 16, 158, 18, 170, 13, 177, 10, 187, 8, 192, 6, 175, 9,
            159, 10,
        ],
        [
            21, 178, 59, 110, 71, 86, 75, 85, 84, 83, 91, 66, 88, 73, 87, 72, 92, 75, 98, 72, 105,
            58, 107, 54, 115, 52, 114, 55, 112, 56, 129, 51, 132, 40, 150, 33, 140, 29, 98, 35, 77,
            42,
        ],
    ],
    [
        [
            42, 121, 96, 66, 108, 43, 111, 40, 117, 44, 123, 32, 120, 36, 119, 33, 127, 33, 134,
            34, 139, 21, 147, 23, 152, 20, 158, 25, 154, 26, 166, 21, 173, 16, 184, 13, 184, 10,
            150, 13, 139, 15,
        ],
        [
            22, 178, 63, 114, 74, 82, 84, 83, 92, 82, 103, 62, 96, 72, 96, 67, 101, 73, 107, 72,
            113, 55, 118, 52, 125, 52, 118, 52, 117, 55, 135, 49, 137, 39, 157, 32, 145, 29, 97,
            33, 77, 40,
        ],
    ],
];

/// Time-frequency resolution change lookup `[lm][4 * transient + 2 * tf_select + flag]`.
pub(super) const TF_SELECT_TABLE: [[i8; 8]; 4] = [
    [0, -1, 0, -1, 0, -1, 0, -1],
    [0, -1, 0, -2, 1, 0, 1, -1],
    [0, -2, 0, -3, 2, 0, 1, -1],
    [0, -2, 0, -3, 3, 0, 1, -1],
];

/// Pulse-cache row offsets indexed by `(lm + 1) * 21 + band` (`-1` denotes an empty half-band).
pub(super) static CACHE_INDEX: [i16; 105] = [
    -1, -1, -1, -1, -1, -1, -1, -1, 0, 0, 0, 0, 41, 41, 41, 82, 82, 123, 164, 200, 222, 0, 0, 0, 0,
    0, 0, 0, 0, 41, 41, 41, 41, 123, 123, 123, 164, 164, 240, 266, 283, 295, 41, 41, 41, 41, 41,
    41, 41, 41, 123, 123, 123, 123, 240, 240, 240, 266, 266, 305, 318, 328, 336, 123, 123, 123,
    123, 123, 123, 123, 123, 240, 240, 240, 240, 305, 305, 305, 318, 318, 343, 351, 358, 364, 240,
    240, 240, 240, 240, 240, 240, 240, 305, 305, 305, 305, 343, 343, 343, 351, 351, 370, 376, 382,
    387,
];

/// Packed PVQ bit-cost table (1/8-bit units minus 1; first byte of each row is max pseudo-pulse).
pub(super) static CACHE_BITS: [u8; 392] = [
    40, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7,
    7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 40, 15, 23, 28, 31, 34, 36, 38, 39, 41, 42, 43, 44, 45, 46, 47,
    47, 49, 50, 51, 52, 53, 54, 55, 55, 57, 58, 59, 60, 61, 62, 63, 63, 65, 66, 67, 68, 69, 70, 71,
    71, 40, 20, 33, 41, 48, 53, 57, 61, 64, 66, 69, 71, 73, 75, 76, 78, 80, 82, 85, 87, 89, 91, 92,
    94, 96, 98, 101, 103, 105, 107, 108, 110, 112, 114, 117, 119, 121, 123, 124, 126, 128, 40, 23,
    39, 51, 60, 67, 73, 79, 83, 87, 91, 94, 97, 100, 102, 105, 107, 111, 115, 118, 121, 124, 126,
    129, 131, 135, 139, 142, 145, 148, 150, 153, 155, 159, 163, 166, 169, 172, 174, 177, 179, 35,
    28, 49, 65, 78, 89, 99, 107, 114, 120, 126, 132, 136, 141, 145, 149, 153, 159, 165, 171, 176,
    180, 185, 189, 192, 199, 205, 211, 216, 220, 225, 229, 232, 239, 245, 251, 21, 33, 58, 79, 97,
    112, 125, 137, 148, 157, 166, 174, 182, 189, 195, 201, 207, 217, 227, 235, 243, 251, 17, 35,
    63, 86, 106, 123, 139, 152, 165, 177, 187, 197, 206, 214, 222, 230, 237, 250, 25, 31, 55, 75,
    91, 105, 117, 128, 138, 146, 154, 161, 168, 174, 180, 185, 190, 200, 208, 215, 222, 229, 235,
    240, 245, 255, 16, 36, 65, 89, 110, 128, 144, 159, 173, 185, 196, 207, 217, 226, 234, 242, 250,
    11, 41, 74, 103, 128, 151, 172, 191, 209, 225, 241, 255, 9, 43, 79, 110, 138, 163, 186, 207,
    227, 246, 12, 39, 71, 99, 123, 144, 164, 182, 198, 214, 228, 241, 253, 9, 44, 81, 113, 142,
    168, 192, 214, 235, 255, 7, 49, 90, 127, 160, 191, 220, 247, 6, 51, 95, 134, 170, 203, 234, 7,
    47, 87, 123, 155, 184, 212, 237, 6, 52, 97, 137, 174, 208, 240, 5, 57, 106, 151, 192, 231, 5,
    59, 111, 158, 202, 243, 5, 55, 103, 147, 187, 224, 5, 60, 113, 161, 206, 248, 4, 65, 122, 175,
    224, 4, 67, 127, 182, 234,
];

/// Per-band maximum usable allocation caps indexed by `21 * (2 * lm + channels - 1) + band`.
pub(super) static CACHE_CAPS: [u8; 168] = [
    224, 224, 224, 224, 224, 224, 224, 224, 160, 160, 160, 160, 185, 185, 185, 178, 178, 168, 134,
    61, 37, 224, 224, 224, 224, 224, 224, 224, 224, 240, 240, 240, 240, 207, 207, 207, 198, 198,
    183, 144, 66, 40, 160, 160, 160, 160, 160, 160, 160, 160, 185, 185, 185, 185, 193, 193, 193,
    183, 183, 172, 138, 64, 38, 240, 240, 240, 240, 240, 240, 240, 240, 207, 207, 207, 207, 204,
    204, 204, 193, 193, 180, 143, 66, 40, 185, 185, 185, 185, 185, 185, 185, 185, 193, 193, 193,
    193, 193, 193, 193, 183, 183, 172, 138, 65, 39, 207, 207, 207, 207, 207, 207, 207, 207, 204,
    204, 204, 204, 201, 201, 201, 188, 188, 176, 141, 66, 40, 193, 193, 193, 193, 193, 193, 193,
    193, 193, 193, 193, 193, 194, 194, 194, 184, 184, 173, 139, 65, 39, 204, 204, 204, 204, 204,
    204, 204, 204, 201, 201, 201, 201, 198, 198, 198, 187, 187, 175, 140, 66, 40,
];

/// Rising 120-sample CELT Vorbis-slope overlap window (`sin(pi/2 * sin^2(pi/2 * (i+0.5)/120))`).
pub static WINDOW120: [f32; 120] = [
    0.000067286965,
    0.00060551346,
    0.001681597,
    0.0032947962,
    0.0054439944,
    0.008127692,
    0.011344001,
    0.015090633,
    0.019364886,
    0.024163635,
    0.029483315,
    0.035319906,
    0.04166891,
    0.04852535,
    0.055883717,
    0.063737996,
    0.07208162,
    0.08090743,
    0.0902077,
    0.09997411,
    0.11019769,
    0.12086883,
    0.13197729,
    0.14351214,
    0.15546177,
    0.1678139,
    0.1805555,
    0.1936729,
    0.20715171,
    0.22097681,
    0.23513243,
    0.24960208,
    0.2643686,
    0.27941418,
    0.2947204,
    0.3102682,
    0.32603788,
    0.3420093,
    0.35816178,
    0.37447408,
    0.39092463,
    0.40749142,
    0.42415214,
    0.44088423,
    0.45766485,
    0.47447103,
    0.49127978,
    0.50806797,
    0.52481264,
    0.5414908,
    0.5580797,
    0.574557,
    0.5909005,
    0.6070884,
    0.6230995,
    0.63891304,
    0.65450895,
    0.66986775,
    0.6849708,
    0.6998001,
    0.7143387,
    0.7285705,
    0.74248046,
    0.7560542,
    0.76927894,
    0.7821426,
    0.7946343,
    0.80674446,
    0.8184646,
    0.8297873,
    0.8407067,
    0.8512178,
    0.861317,
    0.87100184,
    0.88027114,
    0.8891248,
    0.897564,
    0.90559095,
    0.913209,
    0.9204227,
    0.9272374,
    0.93365955,
    0.93969655,
    0.9453567,
    0.9506491,
    0.9555835,
    0.9601707,
    0.9644217,
    0.9683485,
    0.97196335,
    0.97527903,
    0.97830886,
    0.98106617,
    0.9835648,
    0.9858187,
    0.9878419,
    0.9896486,
    0.9912527,
    0.9926685,
    0.9939097,
    0.99499005,
    0.995923,
    0.9967216,
    0.99739873,
    0.99796665,
    0.9984373,
    0.998822,
    0.99913144,
    0.99937606,
    0.99956524,
    0.999708,
    0.9998125,
    0.99988616,
    0.9999356,
    0.999967,
    0.99998516,
    0.9999946,
    0.99999857,
    0.9999998,
    1.0,
];

/// Conservative fractional `log2(k + 1)` reservation table in 1/8-bit units for intensity stereo.
pub(super) const LOG2_FRAC_TABLE: [i32; 24] = [
    0, 8, 13, 16, 19, 21, 23, 24, 26, 27, 28, 29, 30, 31, 32, 32, 33, 34, 34, 35, 36, 36, 37, 37,
];

/// Inverse CDF for allocation tilt (`alloc_trim`, `ftb = 7`).
pub(super) const TRIM_ICDF: [u8; 11] = [126, 124, 119, 109, 87, 41, 19, 9, 4, 2, 0];

/// Inverse CDF for PVQ spreading mode (`ftb = 5`).
pub(super) const SPREAD_ICDF: [u8; 4] = [25, 23, 2, 0];

/// Inverse CDF for pitch-postfilter tapset selection (`ftb = 2`).
pub(super) const TAPSET_ICDF: [u8; 3] = [2, 1, 0];

/// Inverse CDF for low-budget coarse energy deltas (`ftb = 2`).
pub(super) const SMALL_ENERGY_ICDF: [u8; 3] = [2, 1, 0];

/// Pitch-postfilter symmetric FIR tap weights for tapsets 0, 1, and 2 (RFC 6716 §4.3.6).
pub(super) const COMB_GAINS: [[f32; 3]; 3] = [
    [10_048.0 / 32_768.0, 7_112.0 / 32_768.0, 4_248.0 / 32_768.0],
    [15_200.0 / 32_768.0, 8_784.0 / 32_768.0, 0.0],
    [26_208.0 / 32_768.0, 3_280.0 / 32_768.0, 0.0],
];
