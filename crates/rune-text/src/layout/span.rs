//! Re-exports of `rune_text_types::span` specialized to `rune_image::pixels::Pixels`, plus the
//! `procwatch`-tracked `FeatureCache`.

use std::collections::VecDeque;

use crate::engine::Feature;

#[doc(hidden)]
pub type BareIcon = rune_text_types::BareIcon<rune_image::pixels::Pixels>;
pub type PillChip = rune_text_types::PillChip<rune_image::pixels::Pixels>;

pub use rune_text_types::span::{
    CertifiedSpans, ColorSpan, DecorationLine, DecorationStyle, INLINE_BOX, Ink, InlineAlign,
    InlineBox, InlineBoxRun, LineHeightMode, LineWidgetHeight, LineWidgetRun, Link, LinkPaint,
    PillMetrics, Replace, Span, SpanBox, SpanBoxRun, SpanFamily, SpanProof,
    SpanProofStats, SpanStyle, TextDecoration, TextHighlight, flatten_color_spans, flatten_spans,
    is_hidden_size, parse_css_features, push_feature, record_spans_converted, replaced_pill_index,
    reset_span_proof_stats, span_proof_stats,
};
pub(crate) use rune_text_types::span::{
    HIDDEN_SIZE, PILL_BARE, PILL_BOX, SPAN_BOX, flatten_span_styles, is_slice_sorted_disjoint,
    layout_spans, merge_features, merge_variations, pill_index, resolve_layout_spans,
};

/// Static OpenType ligature-enable slice used when `trak` tracking correction requires re-enabling
/// standard/contextual ligatures without allocating a `Vec<FontFeature>`.
pub(crate) const LIGATURES_ON: [Feature; 2] = [
    Feature::new(*b"liga", 1),
    Feature::new(*b"clig", 1),
];

/// Static OpenType ligature-disable slice for monospace code spans and styles.
pub(crate) const LIGATURES_OFF: [Feature; 4] = [
    Feature::new(*b"liga", 0),
    Feature::new(*b"clig", 0),
    Feature::new(*b"calt", 0),
    Feature::new(*b"dlig", 0),
];

/// Returns `features` followed by any [`LIGATURES_OFF`] entry whose tag is not already present,
/// so explicit style or element features can turn monospace ligatures back on.
pub(crate) fn with_ligatures_off(features: &[Feature]) -> Vec<Feature> {
    let unset = LIGATURES_OFF.iter().filter(|l| !features.iter().any(|f| f.tag == l.tag));
    let mut out = Vec::with_capacity(features.len() + LIGATURES_OFF.len());
    out.extend_from_slice(features);
    out.extend(unset.copied());
    out
}

const TRAK_TAG: [u8; 4] = *b"trak";
const FEATURE_CACHE_MAX_ENTRIES: usize = 32;
const FEATURE_CACHE_MAX_FEATURES: usize = 16;
const FEATURE_CACHE_MAX_BYTES: usize = 4096;

/// Parsed CSS `TextStyle::features` entry with `trak` stripped and optional pre-prefixed
/// `LIGATURES_ON` slice for zero-alloc shaping under `trak` tracking correction.
#[derive(Clone)]
pub(crate) struct ParsedStyleFeatures {
    features: std::rc::Rc<[Feature]>,
    ligated: Option<std::rc::Rc<[Feature]>>,
    explicit_trak: Option<bool>,
}

impl ParsedStyleFeatures {
    fn heap_bytes(&self) -> usize {
        let rc_hdr = 2 * std::mem::size_of::<usize>();
        let slices = self
            .features
            .len()
            .saturating_add(self.ligated.as_ref().map_or(0, |l| l.len()))
            .saturating_mul(std::mem::size_of::<Feature>());
        let rc_headers = rc_hdr.saturating_mul(1 + usize::from(self.ligated.is_some()));
        slices
            .saturating_add(rc_headers)
            .saturating_add(std::mem::size_of::<(&'static str, Self)>())
    }
}

/// Resolved OpenType features for a single `TextSystem::layout_input_mode` shaping call.
pub(crate) enum ResolvedFeatures {
    Empty,
    Cached(ParsedStyleFeatures),
    Owned {
        features: Vec<Feature>,
        explicit_trak: Option<bool>,
    },
}

impl ResolvedFeatures {
    #[inline]
    pub(crate) fn features(&self) -> &[Feature] {
        match self {
            Self::Empty => &[],
            Self::Cached(p) => &p.features,
            Self::Owned { features, .. } => features,
        }
    }

    #[inline]
    pub(crate) fn ligated(&self) -> Option<&[Feature]> {
        match self {
            Self::Empty => Some(&LIGATURES_ON),
            Self::Cached(p) => Some(p.ligated.as_deref().unwrap_or(&LIGATURES_ON)),
            Self::Owned { features, .. } => features.is_empty().then_some(&LIGATURES_ON[..]),
        }
    }

    #[cfg_attr(not(test), allow(dead_code))]
    #[inline]
    pub(crate) fn tracked(&self) -> bool {
        self.explicit_trak().unwrap_or(true)
    }

    #[inline]
    pub(crate) fn explicit_trak(&self) -> Option<bool> {
        match self {
            Self::Empty => None,
            Self::Cached(p) => p.explicit_trak,
            Self::Owned { explicit_trak, .. } => *explicit_trak,
        }
    }

    #[inline]
    pub(crate) fn stripped(&self) -> bool {
        match self {
            Self::Empty => false,
            Self::Cached(p) => p.explicit_trak.is_some(),
            Self::Owned { .. } => true,
        }
    }
}

/// Small bounded cache of parsed `&'static str` CSS `TextStyle::features` lists (cleared on
/// `idle_rest`) so repeated and streaming shapes allocate zero `Vec<FontFeature>`s.
#[derive(Default)]
pub(crate) struct FeatureCache {
    /// FIFO in insertion order: evicting the oldest is an O(1) `pop_front`.
    entries: VecDeque<(&'static str, ParsedStyleFeatures)>,
    bytes: usize,
    lease: crate::layout::cache::CacheLease,
}

impl FeatureCache {
    pub(crate) fn heap_bytes(&self) -> usize {
        let slack = self
            .entries
            .capacity()
            .saturating_sub(self.entries.len())
            .saturating_mul(std::mem::size_of::<(&'static str, ParsedStyleFeatures)>());
        self.bytes.saturating_add(slack)
    }

    #[inline]
    fn sync_gauge(&mut self) {
        self.lease.set(self.heap_bytes());
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn gauge_bytes(&self) -> usize {
        self.lease.bytes()
    }

    pub(crate) fn clear(&mut self) {
        self.entries.clear();
        self.entries.shrink_to(0);
        self.bytes = 0;
        self.sync_gauge();
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }

    #[cfg(test)]
    pub(crate) fn bytes(&self) -> usize {
        self.bytes
    }

    fn get_or_parse(&mut self, css: &'static str) -> ParsedStyleFeatures {
        if let Some((_, parsed)) = self.entries.iter().find(|&&(k, _)| {
            k.len() == css.len() && (std::ptr::eq(k.as_ptr(), css.as_ptr()) || k == css)
        }) {
            return parsed.clone();
        }
        // Match Parley's `FontFeatures::Source` stop-at-first-error boundary on malformed CSS.
        let mut features: Vec<Feature> =
            crate::fonts::css::parse_css_feature_list(css).map_while(Result::ok).collect();
        let explicit_trak = features.iter().rev().find(|f| f.tag == TRAK_TAG).map(|f| f.value != 0);
        if explicit_trak.is_some() {
            features.retain(|f| f.tag != TRAK_TAG);
        }
        let feature_count = features.len();
        let ligated = (!features.is_empty()).then(|| {
            let mut v = Vec::with_capacity(LIGATURES_ON.len() + features.len());
            v.extend_from_slice(&LIGATURES_ON);
            v.extend_from_slice(&features);
            std::rc::Rc::from(v)
        });
        let parsed = ParsedStyleFeatures {
            features: std::rc::Rc::from(features),
            ligated,
            explicit_trak,
        };
        let cost = parsed.heap_bytes();
        if feature_count <= FEATURE_CACHE_MAX_FEATURES && cost <= FEATURE_CACHE_MAX_BYTES {
            while self.entries.len() >= FEATURE_CACHE_MAX_ENTRIES
                || self.bytes.saturating_add(cost) > FEATURE_CACHE_MAX_BYTES
            {
                let Some(evicted) = self.entries.pop_front() else {
                    break;
                };
                self.bytes = self.bytes.saturating_sub(evicted.1.heap_bytes());
            }
            self.bytes = self.bytes.saturating_add(cost);
            self.entries.push_back((css, parsed.clone()));
            self.sync_gauge();
        }
        parsed
    }

    pub(crate) fn resolve(
        &mut self,
        style_features: &'static str,
        element_features: &[([u8; 4], u16)],
    ) -> ResolvedFeatures {
        if element_features.is_empty() {
            if style_features.is_empty() {
                return ResolvedFeatures::Empty;
            }
            return ResolvedFeatures::Cached(self.get_or_parse(style_features));
        }
        let (mut features, mut explicit_trak) = if style_features.is_empty() {
            (Vec::with_capacity(element_features.len()), None)
        } else {
            let parsed = self.get_or_parse(style_features);
            let mut v = Vec::with_capacity(parsed.features.len() + element_features.len());
            v.extend_from_slice(&parsed.features);
            (v, parsed.explicit_trak)
        };
        for &(tag, value) in element_features {
            if tag == TRAK_TAG {
                explicit_trak = Some(value != 0);
            } else if let Some(existing) = features.iter_mut().rfind(|f| f.tag == tag) {
                existing.value = value;
            } else {
                features.push(Feature::new(tag, value));
            }
        }
        ResolvedFeatures::Owned { features, explicit_trak }
    }
}
