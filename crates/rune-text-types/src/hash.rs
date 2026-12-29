#![forbid(unsafe_code)]
//! The shaped-layout caches' keys. A text is hashed once per commit into its shape key (see
//! [`crate::el::TextSpec`]), and each width it breaks at only mixes that key with the width, so
//! measuring and re-breaking a long paragraph doesn't rehash its bytes.
use std::hash::{Hash, Hasher};

use crate::{
    CertifiedSpans, InlineBoxRun, LineHeightMode, PillChip, Span, SpanBoxRun, SpanProof, SpanStyle,
    TextBoxEdge, TextBoxTrim, WordBreak,
};
use rune_core::tok::{OpticalSize, TextStyle};

/// A fast, non-cryptographic hasher: byte slices run through a 4-lane parallel folded-multiply
/// loop (two independent 128-bit widening multiplies per 32-byte chunk) and scalar words mix
/// through SplitMix64. Keys are 64 bits and never leave the process, so it needs to avoid
/// accidental collisions, not adversarial ones.
#[derive(Default)]
#[doc(hidden)]
pub struct KeyHasher(u64);

impl KeyHasher {
    /// Resumes hashing from a previously snapshotted [`Hasher::finish`] state.
    ///
    /// Safe because [`KeyHasher::finish`] returns `self.0` without a finalizer.
    #[inline(always)]
    pub const fn from_state(state: u64) -> Self {
        Self(state)
    }
}

const SEED: u64 = 0x243f_6a88_85a3_08d3;
const STYLE_K0: u64 = 0x9e37_79b9_7f4a_7c15;
const STYLE_K1: u64 = 0xbf58_476d_1ce4_e5b9;
const STYLE_K2: u64 = 0x94d0_49bb_1331_11eb;
const HASH_K0: u64 = 0xa076_1d64_78bd_642f;
const HASH_K1: u64 = 0xe703_7ed1_a0b4_28db;
const HASH_K2: u64 = 0x8ebc_6af0_9c88_c6e3;
const HASH_K3: u64 = 0x5899_65cc_7537_4cc3;

/// Bijective 64-bit SplitMix64 (Stafford Mix13) avalanche permutation: strictly invertible so
/// single-word differences never fold-collide and carry-based additions break XOR linearity.
#[inline(always)]
fn mix64(mut x: u64) -> u64 {
    x ^= x >> 30;
    x = x.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x ^= x >> 27;
    x = x.wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

/// 64×64 -> 128-bit widening multiply folded by XORing low and high halves.
#[inline(always)]
fn folded_mul(a: u64, b: u64) -> u64 {
    let prod = (a as u128).wrapping_mul(b as u128);
    (prod as u64) ^ ((prod >> 64) as u64)
}

#[inline(always)]
fn read_u64_le(bytes: &[u8], offset: usize) -> u64 {
    u64::from_le_bytes(bytes[offset..offset + 8].try_into().unwrap())
}

#[inline(always)]
fn read_u32_le(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap())
}

impl Hasher for KeyHasher {
    #[cfg_attr(not(target_arch = "wasm32"), inline(always))]
    fn write(&mut self, bytes: &[u8]) {
        let len = bytes.len();
        if len <= 16 {
            let (a, b) = if len >= 8 {
                (read_u64_le(bytes, 0), read_u64_le(bytes, len - 8))
            } else if len >= 4 {
                (
                    read_u32_le(bytes, 0) as u64,
                    read_u32_le(bytes, len - 4) as u64,
                )
            } else if len > 0 {
                (
                    ((bytes[0] as u64) << 16)
                        | ((bytes[len >> 1] as u64) << 8)
                        | (bytes[len - 1] as u64),
                    0,
                )
            } else {
                (0, 0)
            };
            let s = self.0;
            self.0 = folded_mul(s ^ a ^ HASH_K0, b.wrapping_add(HASH_K1) ^ (len as u64))
                ^ s.rotate_left(27)
                    .wrapping_add(a.wrapping_add(b.rotate_left(13)));
            return;
        }
        let mut s0 = self.0 ^ HASH_K0;
        let mut s1 = self.0.wrapping_add(HASH_K1);
        let mut chunks = bytes.chunks_exact(32);
        for chunk in &mut chunks {
            let w0 = read_u64_le(chunk, 0);
            let w1 = read_u64_le(chunk, 8);
            let w2 = read_u64_le(chunk, 16);
            let w3 = read_u64_le(chunk, 24);
            s0 = folded_mul(w0 ^ s0, w1.wrapping_add(HASH_K2))
                ^ s0.rotate_left(27)
                    .wrapping_add(w0.wrapping_add(w1.rotate_left(13)));
            s1 = folded_mul(w2 ^ s1, w3.wrapping_add(HASH_K3))
                ^ s1.rotate_left(31)
                    .wrapping_add(w2.wrapping_add(w3.rotate_left(17)));
        }
        let rem = chunks.remainder();
        let rlen = rem.len();
        if rlen >= 17 {
            let w0 = read_u64_le(rem, 0);
            let w1 = read_u64_le(rem, 8);
            let w2 = read_u64_le(rem, rlen - 16);
            let w3 = read_u64_le(rem, rlen - 8);
            s0 = folded_mul(w0 ^ s0, w1.wrapping_add(HASH_K2))
                ^ s0.rotate_left(27)
                    .wrapping_add(w0.wrapping_add(w1.rotate_left(13)));
            s1 = folded_mul(w2 ^ s1, w3.wrapping_add(HASH_K3))
                ^ s1.rotate_left(31)
                    .wrapping_add(w2.wrapping_add(w3.rotate_left(17)));
        } else if rlen > 0 {
            let tail = &bytes[len - 16..];
            let t0 = read_u64_le(tail, 0);
            let t1 = read_u64_le(tail, 8);
            s0 = folded_mul(s0 ^ t0, HASH_K2) ^ s0.rotate_left(27).wrapping_add(t0);
            s1 = folded_mul(s1 ^ t1, HASH_K3) ^ s1.rotate_left(31).wrapping_add(t1);
        }
        self.0 = folded_mul(s0 ^ (len as u64), HASH_K2)
            ^ folded_mul(s1 ^ HASH_K1, HASH_K3)
            ^ s0.rotate_left(19).wrapping_add(s1);
    }
    #[inline(always)]
    fn write_u8(&mut self, i: u8) {
        self.write_u64(i as u64)
    }
    #[inline(always)]
    fn write_u16(&mut self, i: u16) {
        self.write_u64(i as u64)
    }
    #[inline(always)]
    fn write_u32(&mut self, i: u32) {
        self.write_u64(i as u64)
    }
    #[inline(always)]
    fn write_usize(&mut self, i: usize) {
        self.write_u64(i as u64)
    }
    #[inline(always)]
    fn write_u64(&mut self, i: u64) {
        self.0 = mix64(self.0.wrapping_add(SEED) ^ i);
    }
    #[inline(always)]
    fn finish(&self) -> u64 {
        self.0
    }
}

/// A key of `text` in `style` at `scale`, with `width` when given (see [`shape_key`]).
/// Colour-only spans resolve at glyph emission and do not enter the key.
pub fn text_hash(
    text: &str,
    spans: &[Span],
    style: TextStyle,
    scale: f32,
    width: Option<f32>,
) -> u64 {
    text_hash_with_proof(text, spans, SpanProof::UNCERTIFIED, style, scale, width)
}

/// Like [`text_hash`], binding `spans` and its internally-proven [`SpanProof`] together so
/// certified paint-only collections skip the layout-span scan.
pub fn text_hash_certified(
    text: &str,
    spans: &CertifiedSpans,
    style: TextStyle,
    scale: f32,
    width: Option<f32>,
) -> u64 {
    text_hash_with_proof(text, spans.as_slice(), spans.proof(), style, scale, width)
}

#[cfg_attr(not(target_arch = "wasm32"), inline(always))]
#[doc(hidden)]
pub fn text_hash_with_proof(
    text: &str,
    spans: &[Span],
    proof: SpanProof,
    style: TextStyle,
    scale: f32,
    width: Option<f32>,
) -> u64 {
    let mut h = KeyHasher::default();
    h.write(text.as_bytes());
    if !spans.is_empty() && !proof.is_paint_only() {
        crate::span::record_spans_scanned(spans.len());
        let mut any = false;
        for s in crate::span::layout_spans(spans) {
            if !any {
                h.write_u64(0x7370_616e_7300_0001);
                any = true;
            }
            s.hash_layout(&mut h);
        }
    }
    // Pack common TextStyle + scale + presence flags into 3 u64 words (3 folded multiplies),
    // skipping empty variations/features strings and cold optional fields.
    let w0 = (style.size.to_bits() as u64) | ((style.weight.to_bits() as u64) << 32);
    let w1 = (style.line_height.to_bits() as u64) | ((style.tracking.to_bits() as u64) << 32);
    let family_tag: u64 = match style.family {
        rune_core::tok::Family::Sans => 0,
        rune_core::tok::Family::Mono => 1,
        rune_core::tok::Family::SystemMono => 2,
        rune_core::tok::Family::Named(_) => 3,
    };
    let (opt_tag, opt_bits): (u64, u32) = match style.optical_size {
        OpticalSize::Auto => (0, 0),
        OpticalSize::FontDefault => (1, 0),
        OpticalSize::Fixed(size) => (2, size.to_bits()),
    };
    let has_var = !style.variations.is_empty();
    let has_feat = !style.features.is_empty();
    let w2 = (scale.to_bits() as u64)
        | ((width.is_some() as u64) << 32)
        | (family_tag << 33)
        | ((style.italic as u64) << 35)
        | (opt_tag << 36)
        | ((has_var as u64) << 38)
        | ((has_feat as u64) << 39);
    // Independent odd lane multipliers + bijective SplitMix64 rounds prevent algebraic
    // cancellation between packed float bit-lanes (size/weight vs line_height/tracking).
    let mut acc = h.0;
    acc = mix64(acc.wrapping_add(STYLE_K0) ^ w0.wrapping_mul(STYLE_K0));
    acc = mix64(acc.wrapping_add(STYLE_K1) ^ w1.wrapping_mul(STYLE_K1));
    acc = mix64(acc.wrapping_add(STYLE_K2) ^ w2.wrapping_mul(STYLE_K2));
    h.0 = acc;
    if let Some(w) = width {
        h.write_u64(w.to_bits() as u64);
    }
    if let rune_core::tok::Family::Named(name) = style.family {
        h.write(name.as_bytes());
    }
    if opt_tag == 2 {
        h.write_u64(opt_bits as u64);
    }
    if has_var {
        h.write(style.variations.as_bytes());
    }
    if has_feat {
        h.write(style.features.as_bytes());
    }
    h.finish()
}

/// Computes `(raw_shape_key, shape_key, break_key)` for a plain (`spans.is_empty()`,
/// `Alignment::Start`, `BaseDirection::Auto`) `layout_rich` call without constructing `TextInput`.
#[cfg_attr(not(target_arch = "wasm32"), inline(always))]
#[doc(hidden)]
pub fn plain_layout_keys(
    text: &str,
    style: TextStyle,
    scale: f32,
    max_width: Option<f32>,
    family_features_hash: u64,
) -> (u64, u64, u64) {
    let raw_sk = text_hash_with_proof(text, &[], SpanProof::UNCERTIFIED, style, scale, None);
    let sk = mix_family_features_hash(raw_sk, family_features_hash);
    let key = break_key(
        sk,
        max_width,
        crate::Alignment::Start,
        None,
        0.0,
        crate::HangingIndent::None,
    );
    (raw_sk, sk, key)
}

/// What shaping depends on: the text, its spans, style and scale, overflow-wrap and pills.
#[doc(hidden)]
pub fn shape_key<P>(
    text: &str,
    spans: &[Span],
    style: TextStyle,
    scale: f32,
    wrap_anywhere: bool,
    pills: &[PillChip<P>],
) -> u64 {
    shape_key_with_proof(
        text,
        spans,
        SpanProof::UNCERTIFIED,
        style,
        scale,
        wrap_anywhere,
        pills,
    )
}

/// Like [`shape_key`], binding `spans` and its internally-proven [`SpanProof`] together so
/// certified paint-only collections skip the layout-span scan.
#[doc(hidden)]
pub fn shape_key_certified<P>(
    text: &str,
    spans: &CertifiedSpans,
    style: TextStyle,
    scale: f32,
    wrap_anywhere: bool,
    pills: &[PillChip<P>],
) -> u64 {
    shape_key_with_proof(
        text,
        spans.as_slice(),
        spans.proof(),
        style,
        scale,
        wrap_anywhere,
        pills,
    )
}

#[doc(hidden)]
pub fn shape_key_with_proof<P>(
    text: &str,
    spans: &[Span],
    proof: SpanProof,
    style: TextStyle,
    scale: f32,
    wrap_anywhere: bool,
    pills: &[PillChip<P>],
) -> u64 {
    let key = text_hash_with_proof(text, spans, proof, style, scale, None);
    if !wrap_anywhere && pills.is_empty() {
        return key;
    }
    let mut h = KeyHasher::default();
    (key, wrap_anywhere).hash(&mut h);
    for p in pills {
        hash_pill_layout(p, &mut h);
    }
    h.finish()
}

/// Hashes every layout-affecting field of a [`PillChip`] into `h`, shared by [`shape_key`] and
/// per-paragraph cache keying so both invalidate identically when a pill's geometry changes.
#[doc(hidden)]
pub fn hash_pill_layout<P>(p: &PillChip<P>, h: &mut impl Hasher) {
    let nonneg_bits = |v: f32| (if v.is_finite() && v > 0.0 { v } else { 0.0 }).to_bits();
    let finite_bits = |v: f32| (if v.is_finite() && v != 0.0 { v } else { 0.0 }).to_bits();
    let replace = |r: &crate::Replace| [r.width, r.ascent, r.descent, r.rise].map(finite_bits);
    (
        p.start,
        p.end,
        p.has_lead_visual(),
        p.pad_x.map(nonneg_bits),
        p.margin_x.map(nonneg_bits),
        p.bare.as_ref().map(|b| {
            (
                b.size.to_bits(),
                b.gap.to_bits(),
                b.replace.as_ref().map(replace),
            )
        }),
    )
        .hash(h);
}

/// Mixes layout-affecting [`SpanBoxRun`] horizontal padding into a [`shape_key`]. Returns `key`
/// unchanged when no box adds horizontal padding, keeping plain text keys identical.
#[doc(hidden)]
pub fn mix_span_boxes(key: u64, span_boxes: &[SpanBoxRun]) -> u64 {
    if !span_boxes.iter().any(|b| b.style.has_padding()) {
        return key;
    }
    let mut h = KeyHasher::default();
    (key, 0x7370_616e_626f_7801u64).hash(&mut h);
    for b in span_boxes {
        if b.style.has_padding() {
            (
                b.start,
                b.end,
                b.style.pad_left().to_bits(),
                b.style.pad_right().to_bits(),
            )
                .hash(&mut h);
        }
    }
    h.finish()
}

/// Mixes per-range [`SpanStyle`] font family and OpenType feature overrides into a [`shape_key`].
/// Returns `key` unchanged when no style has an effect, keeping plain text keys bit-identical.
#[doc(hidden)]
pub fn mix_span_styles(key: u64, span_styles: &[SpanStyle]) -> u64 {
    if !span_styles.iter().any(SpanStyle::has_effect) {
        return key;
    }
    let mut h = KeyHasher::default();
    (key, 0x7370_616e_7374_7901u64).hash(&mut h);
    for s in span_styles {
        if s.has_effect() {
            s.hash(&mut h);
        }
    }
    h.finish()
}

/// Mixes whole-element dynamic OpenType features into a [`shape_key`]. Returns `key` unchanged
/// when empty, keeping plain text keys bit-identical.
#[doc(hidden)]
pub fn mix_element_features(key: u64, features: &[([u8; 4], u16)]) -> u64 {
    if features.is_empty() {
        return key;
    }
    let mut h = KeyHasher::default();
    (key, 0x656c_656d_6665_6174u64).hash(&mut h);
    features.hash(&mut h);
    h.finish()
}

/// Mixes per-font-family default OpenType features into a [`shape_key`]. Returns `key` unchanged
/// when empty, keeping plain text keys bit-identical.
#[doc(hidden)]
pub fn mix_family_features(
    key: u64,
    features: &crate::font_types::FamilyFeatureMap,
) -> u64 {
    mix_family_features_hash(
        key,
        crate::font_types::family_features_map_hash(features),
    )
}

/// Mixes a precomputed per-family feature map hash (`0` when empty) into `key`.
#[inline(always)]
#[doc(hidden)]
pub fn mix_family_features_hash(key: u64, map_hash: u64) -> u64 {
    if map_hash == 0 {
        return key;
    }
    let mut h = KeyHasher::default();
    (key, map_hash).hash(&mut h);
    h.finish()
}

/// Mixes a non-default monospace tab stop width into a [`shape_key`]. Returns `key` unchanged
/// when `tab_columns` equals [`crate::DEFAULT_MONO_TAB_COLUMNS`], keeping plain text keys
/// bit-identical.
#[doc(hidden)]
pub fn mix_mono_tab_columns(key: u64, tab_columns: std::num::NonZeroU8) -> u64 {
    if tab_columns == crate::DEFAULT_MONO_TAB_COLUMNS {
        return key;
    }
    let mut h = KeyHasher::default();
    (key, 0x7461_6263_6f6c_7301u64, tab_columns.get()).hash(&mut h);
    h.finish()
}

/// Mixes a non-default [`LineHeightMode`] into a [`shape_key`]. Returns `key` unchanged when
/// `mode` is [`LineHeightMode::Relative`], keeping plain text keys bit-identical.
#[doc(hidden)]
pub fn mix_line_height_mode(key: u64, mode: LineHeightMode) -> u64 {
    if mode == LineHeightMode::Relative {
        return key;
    }
    let mut h = KeyHasher::default();
    (key, 0x6c69_6e65_686d_6f64u64, mode as u8).hash(&mut h);
    h.finish()
}

/// Mixes a non-default [`WordBreak`] into a [`shape_key`]. Returns `key` unchanged when
/// `mode` is [`WordBreak::Normal`], keeping plain text keys bit-identical.
#[doc(hidden)]
pub fn mix_word_break(key: u64, mode: WordBreak) -> u64 {
    if mode == WordBreak::Normal {
        return key;
    }
    let mut h = KeyHasher::default();
    (key, 0x776f_7264_6272_6b01u64, mode as u8).hash(&mut h);
    h.finish()
}

/// Mixes `wrap_trailing_spaces` into a [`shape_key`]. Returns `key` unchanged when `false`,
/// keeping default text keys bit-identical.
#[doc(hidden)]
pub fn mix_wrap_trailing_spaces(key: u64, enabled: bool) -> u64 {
    if !enabled {
        return key;
    }
    let mut h = KeyHasher::default();
    (key, 0x7772_6170_7473_7063u64).hash(&mut h);
    h.finish()
}

/// Mixes a non-default [`TextBoxTrim`] and [`TextBoxEdge`] into a [`shape_key`]. Returns `key`
/// unchanged when `trim` is [`TextBoxTrim::None`], keeping untrimmed text keys bit-identical.
#[doc(hidden)]
pub fn mix_text_box_trim(key: u64, trim: TextBoxTrim, edge: TextBoxEdge) -> u64 {
    if trim == TextBoxTrim::None {
        return key;
    }
    let mut h = KeyHasher::default();
    let tag = (trim as u8) | ((edge.over as u8) << 2) | ((edge.under as u8) << 4);
    (key, 0x7462_6f78_7472_696du64, tag).hash(&mut h);
    h.finish()
}

/// Mixes non-default element word spacing, font width, and font-synthesis policy into a
/// [`shape_key`]. Returns `key` unchanged when all three match their defaults, keeping plain text
/// keys bit-identical.
#[doc(hidden)]
pub fn mix_font_extras(
    key: u64,
    word_spacing: f32,
    font_width: crate::FontWidth,
    font_synthesis: crate::FontSynthesis,
) -> u64 {
    if word_spacing == 0.0 && font_width == crate::FontWidth::NORMAL && font_synthesis.is_all() {
        return key;
    }
    let ws_bits = if word_spacing == 0.0 { 0u32 } else { word_spacing.to_bits() };
    let mut h = KeyHasher::default();
    (key, 0x666f_6e74_6578_7401u64, ws_bits, font_width.ratio().to_bits(), font_synthesis.bits())
        .hash(&mut h);
    h.finish()
}

/// Mixes an explicit per-element content [`Language`] into a [`shape_key`]. Returns `key`
/// unchanged when `language` is `None`, keeping plain text keys bit-identical.
#[doc(hidden)]
pub fn mix_language(key: u64, language: Option<crate::Language>) -> u64 {
    let Some(lang) = language else {
        return key;
    };
    let mut h = KeyHasher::default();
    (key, 0x6c61_6e67_7561_6765u64, lang).hash(&mut h);
    h.finish()
}

/// Mixes no-wrap byte ranges into a [`shape_key`]. Returns `key` unchanged when
/// `no_wrap_ranges` is empty, keeping plain text keys bit-identical.
#[doc(hidden)]
pub fn mix_no_wrap_ranges(key: u64, no_wrap_ranges: &[(u32, u32)]) -> u64 {
    if no_wrap_ranges.is_empty() {
        return key;
    }
    let mut h = KeyHasher::default();
    (key, 0x6e6f_7772_6170_0001u64).hash(&mut h);
    for &(start, end) in no_wrap_ranges {
        if start < end {
            (start, end).hash(&mut h);
        }
    }
    h.finish()
}

/// Mixes in-flow [`InlineBoxRun`] slots into a [`shape_key`]. Returns `key` unchanged when
/// `inline_boxes` is empty, keeping plain text keys bit-identical.
#[doc(hidden)]
pub fn mix_inline_boxes(key: u64, inline_boxes: &[InlineBoxRun]) -> u64 {
    if inline_boxes.is_empty() {
        return key;
    }
    let mut h = KeyHasher::default();
    (key, 0x696e_6c69_6e65_6278u64).hash(&mut h);
    for b in inline_boxes {
        (
            b.at,
            b.slot.width().to_bits(),
            b.slot.height().to_bits(),
            b.slot.alignment(),
            b.slot.baseline_offset().map(f32::to_bits),
            b.slot.keeps_with_prev(),
            b.slot.keeps_with_next(),
        )
            .hash(&mut h);
    }
    h.finish()
}

/// Mixes `El::line_widget` block-widget slots into a [`shape_key`]. Returns `key` unchanged when
/// `line_widgets` is empty, keeping plain text keys bit-identical.
#[doc(hidden)]
pub fn mix_line_widgets(key: u64, line_widgets: &[crate::LineWidgetRun]) -> u64 {
    if line_widgets.is_empty() {
        return key;
    }
    let mut h = KeyHasher::default();
    (key, 0x6c69_6e65_7769_6467u64).hash(&mut h);
    for w in line_widgets {
        (w.at, w.height.to_bits()).hash(&mut h);
    }
    h.finish()
}

/// [`shape_key`] for a paragraph laid out in `base`: left to right keeps the key, the others
/// salt it, as their bidi levels shape the same text differently.
#[doc(hidden)]
pub fn directed(key: u64, base: crate::BaseDirection) -> u64 {
    match base {
        crate::BaseDirection::Auto => key,
        crate::BaseDirection::Rtl => key ^ 0x6a09_e667_f3bc_c909,
        crate::BaseDirection::Ltr => key ^ 0xbb67_ae85_84ca_a73b,
    }
}

/// Mixes byte-order (forced LTR without UAX #9 bidi reordering) into a [`shape_key`].
/// Returns `key` unchanged when `byte_order` is false.
#[doc(hidden)]
pub fn byte_ordered(key: u64, byte_order: bool) -> u64 {
    if byte_order {
        key ^ 0x510e_527f_ade6_82d1
    } else {
        key
    }
}

/// A shaping broken at `max_width`, aligned and block-, first-line-, or hanging-indented: the
/// shape key itself when the layout is unwrapped, start-aligned and unindented.
#[cfg_attr(not(target_arch = "wasm32"), inline(always))]
#[doc(hidden)]
pub fn break_key(
    shape: u64,
    max_width: Option<f32>,
    align: crate::Alignment,
    blocks: Option<&[crate::Block]>,
    text_indent: f32,
    hanging_indent: crate::HangingIndent,
) -> u64 {
    let hang_bits = hanging_indent.hash_bits();
    if max_width.is_none()
        && align == crate::Alignment::Start
        && blocks.is_none()
        && text_indent == 0.0
        && hang_bits == (0, 0)
    {
        return shape;
    }
    let mut h = KeyHasher(shape);
    let mw_bits = max_width.map_or(0u64, |w| (w.to_bits() as u64) | (1u64 << 32));
    let flags = ((align as u8) as u64) << 33
        | ((blocks.is_some() as u64) << 37)
        | (((text_indent != 0.0) as u64) << 38)
        | (((hang_bits != (0, 0)) as u64) << 39);
    h.write_u64(mw_bits | flags);
    if let Some(blocks) = blocks {
        blocks.hash(&mut h);
    }
    if text_indent != 0.0 {
        h.write_u64(text_indent.to_bits() as u64);
    }
    if hang_bits != (0, 0) {
        h.write_u64((hang_bits.0 as u64) | ((hang_bits.1 as u64) << 8));
    }
    h.finish()
}

/// Mixes non-default [`crate::LineLayout`] overrides into a [`break_key`] (trailing defaults
/// trimmed so empty and all-default slices return `key` unchanged).
#[doc(hidden)]
pub fn mix_line_layouts(key: u64, layouts: &[crate::LineLayout]) -> u64 {
    let trimmed = crate::spec::trim_line_layouts(layouts);
    if trimmed.is_empty() {
        return key;
    }
    let mut h = KeyHasher::default();
    (key, 0x6c69_6e65_6c61_796fu64, trimmed.len()).hash(&mut h);
    for ll in trimmed {
        ll.hash_bits().hash(&mut h);
    }
    h.finish()
}

/// Mixes non-default [`CodeBlockLayout`] settings into a [`break_key`] when `blocks` contains
/// [`crate::Block::Code`]. Returns `key` unchanged otherwise.
#[doc(hidden)]
pub fn mix_code_block(
    key: u64,
    code_block: crate::CodeBlockLayout,
    blocks: Option<&[crate::Block]>,
) -> u64 {
    if code_block.is_default() || blocks.is_none_or(|b| !b.contains(&crate::Block::Code)) {
        return key;
    }
    let mut h = KeyHasher::default();
    (key, 0x636f_6465_626c_6b01u64).hash(&mut h);
    code_block.hash_bits(&mut h);
    h.finish()
}

/// A truncated or line-clamped cut of `shape` at `max_width`.
#[doc(hidden)]
pub fn elide_key(
    shape: u64,
    mode: u8,
    param: usize,
    max_width: f32,
    align: crate::Alignment,
    blocks: Option<&[crate::Block]>,
) -> u64 {
    let mut h = KeyHasher::default();
    (shape, mode, param, max_width.to_bits(), align as u8, blocks).hash(&mut h);
    h.finish()
}

/// A run's text hashed alone, so each style and scale only mixes it in (see [`super::Run`]).
#[doc(hidden)]
pub fn run_hash(text: &str) -> u64 {
    let mut h = KeyHasher::default();
    text.hash(&mut h);
    h.finish()
}

/// A run's key at one style and scale.
#[doc(hidden)]
pub fn run_key(run: u64, style: TextStyle, scale: f32) -> u64 {
    let mut h = KeyHasher::default();
    (run, text_hash("", &[], style, scale, None)).hash(&mut h);
    h.finish()
}

#[cfg(test)]
#[path = "hash_tests.rs"]
mod tests;
