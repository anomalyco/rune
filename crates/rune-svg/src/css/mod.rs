//! SVG CSS cascade: `<style>` blocks, inline `style="..."`, presentation attributes,
//! `!important`, specificity ordering, and `inherit`/`initial`.

pub mod color;
pub(crate) mod parse;
#[cfg(test)]
mod props_tests;
pub(crate) mod selector;

use std::collections::HashMap;

use crate::limits::{
    CompileBudget, MAX_CSS_RULES, MAX_TOTAL_INLINE_STYLE_BYTES,
    MAX_TOTAL_INLINE_STYLE_DECLARATIONS, SvgError,
};
use crate::xml::{NodeId, NsKind, XmlDoc};
#[cfg(not(feature = "animated"))]
use parse::parse_stylesheet;
use parse::{
    SheetBudget, StyleRule, check_inline_style_len, strip_css_comments_into,
    validate_inline_style_budget, visit_declarations,
};
use selector::ElementKey;

/// Upper bound on byte length of any known [`PropId`] name (`"color-interpolation-filters"` = 27).
const MAX_PROP_NAME_LEN: usize = 32;

/// Number of matched `<style>` rule indices stored inline on the stack before spilling to `Vec`.
const INLINE_MATCHED_RULES: usize = 16;

/// Stack bitset width (in 64-bit words) for deduplicating repeated class-bucket hits across
/// up to [`MAX_CSS_RULES`] parsed rules without heap allocation.
const CLASS_SEEN_WORDS: usize = MAX_CSS_RULES.div_ceil(64);

macro_rules! define_props {
    ($( $(#[$meta:meta])* $variant:ident = $idx:literal => $name:literal, )*) => {
        /// Closed set of SVG presentation attributes participating in the CSS cascade.
        ///
        /// Discriminants are strictly ordered for `InheritedStyle::apply_props`'s ascending
        /// bitmask traversal:
        /// - `FontSize` precedes `StrokeWidth`, `StrokeDashoffset`, and `LetterSpacing`
        ///   so `em`/`ex` lengths resolve against the element's updated font size.
        /// - `Color` precedes `Fill` and `Stroke` so `currentColor` sees the updated `color`.
        /// - `Marker` precedes `MarkerStart`, `MarkerMid`, and `MarkerEnd` so the shorthand
        ///   runs before side-specific overrides.
        #[repr(u8)]
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub(crate) enum PropId {
            $( $(#[$meta])* $variant = $idx, )*
        }

        impl PropId {
            /// Total number of presentation attributes in the closed cascade set.
            pub(crate) const COUNT: usize = Self::ALL.len();

            const ALL: &[Self] = &[ $( $(#[$meta])* Self::$variant, )* ];

            /// Looks up an exact lowercase SVG presentation attribute or CSS property name.
            pub(crate) fn from_name(name: &str) -> Option<Self> {
                match name {
                    $( $(#[$meta])* $name => Some(Self::$variant), )*
                    _ => None,
                }
            }

            /// Looks up an SVG CSS property name ASCII case-insensitively without heap allocation.
            #[inline]
            pub(crate) fn from_name_ascii_case_insensitive(name: &str) -> Option<Self> {
                if let Some(id) = Self::from_name(name) {
                    return Some(id);
                }
                if name.len() > MAX_PROP_NAME_LEN
                    || !name.is_ascii()
                    || !name.as_bytes().iter().any(u8::is_ascii_uppercase)
                {
                    return None;
                }
                let mut buf = [0u8; MAX_PROP_NAME_LEN];
                for (dst, &src) in buf.iter_mut().zip(name.as_bytes()) {
                    *dst = src.to_ascii_lowercase();
                }
                std::str::from_utf8(&buf[..name.len()])
                    .ok()
                    .and_then(Self::from_name)
            }

            /// Returns the property variant for a valid bit index (`0..PropId::COUNT`).
            #[inline]
            pub(crate) const fn from_index(idx: u8) -> Self {
                Self::ALL[idx as usize]
            }

            /// Returns the single-bit mask corresponding to this property.
            #[inline]
            pub(crate) const fn bit(self) -> u64 {
                1u64 << (self as u8)
            }

            #[cfg(test)]
            pub(crate) const fn name(self) -> &'static str {
                match self {
                    $( $(#[$meta])* Self::$variant => $name, )*
                }
            }
        }
    };
}

define_props! {
    FontSize = 0 => "font-size",
    Color = 1 => "color",
    Fill = 2 => "fill",
    FillOpacity = 3 => "fill-opacity",
    FillRule = 4 => "fill-rule",
    ClipRule = 5 => "clip-rule",
    Stroke = 6 => "stroke",
    StrokeOpacity = 7 => "stroke-opacity",
    StrokeWidth = 8 => "stroke-width",
    StrokeLinecap = 9 => "stroke-linecap",
    StrokeLinejoin = 10 => "stroke-linejoin",
    StrokeMiterlimit = 11 => "stroke-miterlimit",
    StrokeDasharray = 12 => "stroke-dasharray",
    StrokeDashoffset = 13 => "stroke-dashoffset",
    Visibility = 14 => "visibility",
    PaintOrder = 15 => "paint-order",
    ShapeRendering = 16 => "shape-rendering",
    Marker = 17 => "marker",
    MarkerStart = 18 => "marker-start",
    MarkerMid = 19 => "marker-mid",
    MarkerEnd = 20 => "marker-end",
    FontFamily = 21 => "font-family",
    FontWeight = 22 => "font-weight",
    FontStyle = 23 => "font-style",
    TextAnchor = 24 => "text-anchor",
    DominantBaseline = 25 => "dominant-baseline",
    LetterSpacing = 26 => "letter-spacing",
    Opacity = 27 => "opacity",
    MixBlendMode = 28 => "mix-blend-mode",
    Display = 29 => "display",
    VectorEffect = 30 => "vector-effect",
    ClipPath = 31 => "clip-path",
    Mask = 32 => "mask",
    Filter = 33 => "filter",
    Isolation = 34 => "isolation",
    MaskType = 35 => "mask-type",
    StopColor = 36 => "stop-color",
    StopOpacity = 37 => "stop-opacity",
    FloodColor = 38 => "flood-color",
    FloodOpacity = 39 => "flood-opacity",
    WordSpacing = 40 => "word-spacing",
    ColorInterpolationFilters = 41 => "color-interpolation-filters",
    Overflow = 42 => "overflow",
    #[cfg(feature = "animated")] Transform = 43 => "transform",
    #[cfg(feature = "animated")] TransformOrigin = 44 => "transform-origin",
    #[cfg(feature = "animated")] TransformBox = 45 => "transform-box",
    #[cfg(feature = "animated")] Animation = 46 => "animation",
    #[cfg(feature = "animated")] AnimationName = 47 => "animation-name",
    #[cfg(feature = "animated")] AnimationDuration = 48 => "animation-duration",
    #[cfg(feature = "animated")] AnimationTimingFunction = 49 => "animation-timing-function",
    #[cfg(feature = "animated")] AnimationDelay = 50 => "animation-delay",
    #[cfg(feature = "animated")] AnimationIterationCount = 51 => "animation-iteration-count",
    #[cfg(feature = "animated")] AnimationDirection = 52 => "animation-direction",
    #[cfg(feature = "animated")] AnimationFillMode = 53 => "animation-fill-mode",
    #[cfg(feature = "animated")] AnimationPlayState = 54 => "animation-play-state",
}

const _: () = assert!(PropId::COUNT <= 64);

/// Bitmask of non-inherited CSS transform and animation properties (empty when `animated` is off).
#[cfg(feature = "animated")]
pub(crate) const ANIM_PROP_MASK: u64 = PropId::Transform.bit()
    | PropId::TransformOrigin.bit()
    | PropId::TransformBox.bit()
    | PropId::Animation.bit()
    | PropId::AnimationName.bit()
    | PropId::AnimationDuration.bit()
    | PropId::AnimationTimingFunction.bit()
    | PropId::AnimationDelay.bit()
    | PropId::AnimationIterationCount.bit()
    | PropId::AnimationDirection.bit()
    | PropId::AnimationFillMode.bit()
    | PropId::AnimationPlayState.bit();
#[cfg(not(feature = "animated"))]
pub(crate) const ANIM_PROP_MASK: u64 = 0;

#[derive(Clone, Copy, Debug)]
enum PropVal<'a> {
    Borrowed(&'a str),
    Owned { start: u32, len: u32 },
}

/// Lifetime-free scratch buffers reused across [`Stylesheet::resolve_props_with`] calls when the
/// owning `XmlDoc` lives in a growable container.
#[derive(Clone, Debug, Default)]
pub(crate) struct CssScratch {
    owned_inline: String,
    matched: Vec<u32>,
    candidates: Vec<u32>,
}

impl CssScratch {
    #[inline]
    const fn new() -> Self {
        Self {
            owned_inline: String::new(),
            matched: Vec::new(),
            candidates: Vec::new(),
        }
    }

    #[inline]
    pub(crate) fn clear(&mut self) {
        self.owned_inline.clear();
        self.matched.clear();
        self.candidates.clear();
    }

    pub(crate) fn clear_and_cap(&mut self, max_bytes: usize, max_entries: usize) -> bool {
        let kept = crate::compile::scratch::cap_string(&mut self.owned_inline, max_bytes)
            | crate::compile::scratch::cap_vec(&mut self.matched, max_entries)
            | crate::compile::scratch::cap_vec(&mut self.candidates, max_entries);
        kept > 0
    }

    #[cfg(test)]
    pub(crate) fn test_caps(&self) -> (usize, usize, usize) {
        (
            self.owned_inline.capacity(),
            self.matched.capacity(),
            self.candidates.capacity(),
        )
    }

    #[cfg(test)]
    pub(crate) fn test_is_empty(&self) -> bool {
        self.owned_inline.is_empty() && self.matched.is_empty() && self.candidates.is_empty()
    }

    #[cfg(test)]
    pub(crate) fn test_reserve(&mut self, bytes: usize, entries: usize) {
        self.owned_inline.reserve(bytes);
        self.matched.reserve(entries);
        self.candidates.reserve(entries);
    }
}

/// Fixed-slot resolved CSS/presentation property map for one SVG element.
///
/// Backed by a 64-bit presence mask (`PropId::COUNT <= 64`) so consumers and resets touch only
/// the few properties actually set. Comment-free values borrow directly from `XmlDoc` or
/// `Stylesheet`; inline values requiring comment stripping live in `scratch.owned_inline` and
/// are referenced by `(start, len)` offsets so this struct is never self-referential.
#[derive(Clone, Debug)]
pub(crate) struct ResolvedProps<'a> {
    mask: u64,
    vals: [PropVal<'a>; PropId::COUNT],
    scratch: CssScratch,
}

impl Default for ResolvedProps<'_> {
    #[inline]
    fn default() -> Self {
        Self::new()
    }
}

impl<'a> ResolvedProps<'a> {
    /// Creates an empty property map with zero heap allocations.
    #[inline]
    pub(crate) const fn new() -> Self {
        Self {
            mask: 0,
            vals: [PropVal::Borrowed(""); PropId::COUNT],
            scratch: CssScratch::new(),
        }
    }

    #[inline]
    pub(crate) fn with_scratch(scratch: CssScratch) -> Self {
        Self {
            mask: 0,
            vals: [PropVal::Borrowed(""); PropId::COUNT],
            scratch,
        }
    }

    /// Returns the underlying reusable scratch buffers for a subsequent resolution call.
    #[inline]
    pub(crate) fn into_scratch(self) -> CssScratch {
        self.scratch
    }

    /// Clears all populated slots in `O(popcount(mask))` while retaining scratch capacities.
    #[inline]
    pub(crate) fn clear(&mut self) {
        let mut m = self.mask;
        while m != 0 {
            let bit = m.trailing_zeros() as usize;
            m &= m - 1;
            self.vals[bit] = PropVal::Borrowed("");
        }
        self.mask = 0;
        self.scratch.owned_inline.clear();
    }

    /// Returns the bitmask of populated properties (bit `id as u8`).
    #[inline]
    pub(crate) const fn mask(&self) -> u64 {
        self.mask
    }

    /// Stores a borrowed property value for `id`.
    #[inline]
    pub(crate) fn set_borrowed(&mut self, id: PropId, val: &'a str) {
        set_slot(&mut self.mask, &mut self.vals, id, PropVal::Borrowed(val));
    }

    /// Returns the winning value for `id`, if present.
    #[inline]
    pub(crate) fn get(&self, id: PropId) -> Option<&str> {
        if self.mask & id.bit() == 0 {
            return None;
        }
        match self.vals[id as usize] {
            PropVal::Borrowed(s) => Some(s),
            PropVal::Owned { start, len } => {
                let start = start as usize;
                Some(&self.scratch.owned_inline[start..start + len as usize])
            }
        }
    }
}

#[inline]
fn set_slot<'a>(
    mask: &mut u64,
    vals: &mut [PropVal<'a>; PropId::COUNT],
    id: PropId,
    val: PropVal<'a>,
) {
    *mask |= id.bit();
    vals[id as usize] = val;
}

#[inline]
fn apply_inline_slot<'a>(
    mask: &mut u64,
    vals: &mut [PropVal<'a>; PropId::COUNT],
    important_mask: &mut u64,
    id: PropId,
    val: PropVal<'a>,
    important: bool,
) {
    let bit = id.bit();
    if important {
        *important_mask |= bit;
        *mask |= bit;
        vals[id as usize] = val;
    } else if *important_mask & bit == 0 {
        *mask |= bit;
        vals[id as usize] = val;
    }
}

/// SipHash-backed rule index partitioning each matchable rule into at most one narrowest
/// rightmost-compound bucket (`id` > `class` > `tag` > `universal`).
///
/// Uses `std::collections::HashMap` (SipHash) because selector keys, IDs, classes, and tags come
/// from untrusted SVG input. Every bucket preserves ascending `rule_idx` (`source_order`) and keys
/// keep exact XML case sensitivity to match `selector::matches_compound_tail`.
#[derive(Clone, Debug, Default)]
struct RuleIndex {
    by_id: HashMap<Box<str>, Vec<u32>>,
    by_class: HashMap<Box<str>, Vec<u32>>,
    by_tag: HashMap<Box<str>, Vec<u32>>,
    universal: Vec<u32>,
}

impl RuleIndex {
    fn build(rules: &[StyleRule]) -> Self {
        let mut index = Self::default();
        for (idx, rule) in rules.iter().enumerate() {
            let Some(last) = rule.selector.parts.last() else {
                continue;
            };
            if last.unsupported || rule.selector.parts.iter().any(|p| p.unsupported) {
                continue;
            }
            let rule_idx = idx as u32;
            if let Some(id) = last.ids.first() {
                insert_bucket(&mut index.by_id, id, rule_idx);
            } else if let Some(class) = last.classes.first() {
                insert_bucket(&mut index.by_class, class, rule_idx);
            } else if let Some(tag) = last.tag.as_ref() {
                insert_bucket(&mut index.by_tag, tag, rule_idx);
            } else {
                index.universal.push(rule_idx);
            }
        }
        index
    }

    #[inline]
    fn is_empty(&self) -> bool {
        self.by_id.is_empty()
            && self.by_class.is_empty()
            && self.by_tag.is_empty()
            && self.universal.is_empty()
    }

    fn collect_candidates(
        &self,
        target: ElementKey<'_>,
        candidates: &mut Vec<u32>,
        budget: &mut CompileBudget,
    ) -> Result<(), SvgError> {
        candidates.clear();
        let mut needs_sort = false;
        let mut needs_dedup = false;

        if let Some(id) = target.id
            && !id.is_empty()
            && !self.by_id.is_empty()
            && let Some(bucket) = self.by_id.get(id)
        {
            charge_or_clear(budget, candidates, bucket.len())?;
            append_bucket(candidates, bucket, &mut needs_sort);
        }
        if let Some(cls) = target.class
            && !cls.is_empty()
            && !self.by_class.is_empty()
        {
            if cls.as_bytes().iter().any(u8::is_ascii_whitespace) {
                // Class buckets are pairwise disjoint and non-empty, so `bucket[0]` uniquely
                // identifies each bucket and guards against repeated tokens like `class="a a"`
                // without allocating or amplifying `candidates`.
                let mut seen = [0u64; CLASS_SEEN_WORDS];
                for tok in cls.split_ascii_whitespace() {
                    charge_or_clear(budget, candidates, 1)?;
                    let Some(bucket) = self.by_class.get(tok) else {
                        continue;
                    };
                    let Some(&first) = bucket.first() else {
                        continue;
                    };
                    charge_or_clear(budget, candidates, bucket.len())?;
                    let bit_idx = first as usize;
                    if let Some(word) = seen.get_mut(bit_idx >> 6) {
                        let bit = 1u64 << (bit_idx & 63);
                        if *word & bit != 0 {
                            continue;
                        }
                        *word |= bit;
                    } else {
                        needs_dedup = true;
                    }
                    append_bucket(candidates, bucket, &mut needs_sort);
                }
            } else {
                charge_or_clear(budget, candidates, 1)?;
                if let Some(bucket) = self.by_class.get(cls) {
                    charge_or_clear(budget, candidates, bucket.len())?;
                    append_bucket(candidates, bucket, &mut needs_sort);
                }
            }
        }
        if !self.by_tag.is_empty()
            && let Some(bucket) = self.by_tag.get(target.tag)
        {
            charge_or_clear(budget, candidates, bucket.len())?;
            append_bucket(candidates, bucket, &mut needs_sort);
        }
        if !self.universal.is_empty() {
            charge_or_clear(budget, candidates, self.universal.len())?;
            append_bucket(candidates, &self.universal, &mut needs_sort);
        }

        if needs_sort || needs_dedup {
            rune_core::sort::sort_u32(candidates);
            if needs_dedup {
                candidates.dedup();
            }
        }
        Ok(())
    }
}

fn insert_bucket(map: &mut HashMap<Box<str>, Vec<u32>>, key: &str, rule_idx: u32) {
    if let Some(bucket) = map.get_mut(key) {
        bucket.push(rule_idx);
    } else {
        map.insert(Box::from(key), vec![rule_idx]);
    }
}

#[inline]
fn charge_or_clear(
    budget: &mut CompileBudget,
    candidates: &mut Vec<u32>,
    work: usize,
) -> Result<(), SvgError> {
    let res = budget.charge_css_work(work);
    if res.is_err() {
        candidates.clear();
    }
    res
}

#[inline]
fn append_bucket(candidates: &mut Vec<u32>, bucket: &[u32], needs_sort: &mut bool) {
    let Some(&first) = bucket.first() else {
        return;
    };
    if let Some(&prev) = candidates.last()
        && prev >= first
    {
        *needs_sort = true;
    }
    candidates.extend_from_slice(bucket);
}

/// Parsed document stylesheet collected from all SVG `<style>` elements.
#[derive(Clone, Debug, Default)]
pub(crate) struct Stylesheet {
    pub(crate) rules: Vec<StyleRule>,
    index: RuleIndex,
    pub(crate) total_inline_bytes: usize,
    pub(crate) total_inline_decls: usize,
    #[cfg(feature = "animated")]
    pub(crate) keyframes: HashMap<Box<str>, crate::anim::css::KeyframesRule>,
    #[cfg(feature = "animated")]
    pub(crate) has_smil_elements: bool,
}

impl Stylesheet {
    #[cfg(feature = "animated")]
    pub(crate) fn estimated_bytes(&self) -> usize {
        let mut total = self.rules.capacity().saturating_mul(std::mem::size_of::<StyleRule>());
        for r in &self.rules {
            total = total.saturating_add(r.declarations.capacity().saturating_mul(std::mem::size_of::<parse::Declaration>()));
            for d in &r.declarations { total = total.saturating_add(d.value.len()); }
        }
        for (k, v) in &self.keyframes {
            total = total.saturating_add(k.len()).saturating_add(v.estimated_bytes());
        }
        total
    }

    /// Collects and parses all `<style>` blocks in `doc` iteratively, plus validates combined
    /// source inline `style="..."` budgets across all elements without allocating declarations.
    pub(crate) fn from_doc(doc: &XmlDoc, budget: &mut CompileBudget) -> Result<Self, SvgError> {
        let mut sheet = Self::default();
        let mut sheet_budget = SheetBudget::default();
        let mut inline_budget = SheetBudget::default();
        let mut comment_buf = String::new();

        for id in 0..doc.nodes.len() as NodeId {
            if let Some((NsKind::Svg, tag)) = doc.element_tag(id) {
                #[cfg(feature = "animated")]
                if matches!(tag, "animate" | "animateTransform" | "animateMotion" | "set") {
                    sheet.has_smil_elements = true;
                }
                if tag == "style" {
                    let is_css = doc.attr(id, "type").is_none_or(|t| {
                        t.trim().is_empty() || t.trim().eq_ignore_ascii_case("text/css")
                    });
                    if is_css {
                        let text = doc.collect_text(id, budget.max_bytes)?;
                        #[cfg(feature = "animated")]
                        parse::parse_stylesheet_with_keyframes(&text, &mut sheet.rules, &mut sheet.keyframes, &mut sheet_budget)?;
                        #[cfg(not(feature = "animated"))]
                        parse_stylesheet(&text, &mut sheet.rules, &mut sheet_budget)?;
                    }
                }
                if let Some(inline) = doc.attr(id, "style") {
                    sheet.total_inline_bytes = sheet.total_inline_bytes.saturating_add(inline.len());
                    if sheet.total_inline_bytes > MAX_TOTAL_INLINE_STYLE_BYTES {
                        return Err(SvgError::new(format!(
                            "SVG inline styles exceed maximum combined size of {MAX_TOTAL_INLINE_STYLE_BYTES} bytes"
                        )));
                    }
                    let decl_count = validate_inline_style_budget(
                        inline,
                        &mut inline_budget,
                        &mut comment_buf,
                    )?;
                    sheet.total_inline_decls = sheet.total_inline_decls.saturating_add(decl_count);
                    if sheet.total_inline_decls > MAX_TOTAL_INLINE_STYLE_DECLARATIONS {
                        return Err(SvgError::new(format!(
                            "SVG inline styles exceed maximum combined count of {MAX_TOTAL_INLINE_STYLE_DECLARATIONS} declarations"
                        )));
                    }
                }
            }
        }
        if !sheet.rules.is_empty() {
            sheet.index = RuleIndex::build(&sheet.rules);
        }
        Ok(sheet)
    }

    /// Computes the winning CSS/presentation property map for the element at `ancestors.last()`.
    pub(crate) fn resolve_props<'a>(
        &'a self,
        doc: &'a XmlDoc,
        ancestors: &[NodeId],
        budget: &mut CompileBudget,
    ) -> Result<ResolvedProps<'a>, SvgError> {
        self.resolve_props_with(doc, ancestors, budget, CssScratch::new())
    }

    /// Computes the winning CSS/presentation property map while reusing `scratch` buffers.
    pub(crate) fn resolve_props_with<'a>(
        &'a self,
        doc: &'a XmlDoc,
        ancestors: &[NodeId],
        budget: &mut CompileBudget,
        scratch: CssScratch,
    ) -> Result<ResolvedProps<'a>, SvgError> {
        let mut out = ResolvedProps::with_scratch(scratch);
        self.resolve_props_into(doc, ancestors, budget, &mut out)?;
        Ok(out)
    }

    /// Resolves the winning CSS/presentation properties for `ancestors.last()` into `out`,
    /// reusing `out`'s storage and scratch buffers.
    ///
    /// Cascade priority (lowest -> highest):
    /// 1. Presentation attributes on the element
    /// 2. Normal `<style>` rules sorted by `(specificity, source_order)`
    /// 3. Normal inline `style="..."` declarations
    /// 4. `!important` `<style>` rules sorted by `(specificity, source_order)`
    /// 5. `!important` inline `style="..."` declarations
    pub(crate) fn resolve_props_into<'a>(
        &'a self,
        doc: &'a XmlDoc,
        ancestors: &[NodeId],
        budget: &mut CompileBudget,
        out: &mut ResolvedProps<'a>,
    ) -> Result<(), SvgError> {
        out.clear();
        let Some(&node) = ancestors.last() else {
            return Ok(());
        };

        let mut elem_id: Option<&'a str> = None;
        let mut elem_class: Option<&'a str> = None;
        let mut inline_style: Option<&'a str> = None;
        // 1. Presentation attributes (XML local names are case-sensitive), capturing the first
        //    unprefixed `id`, `class`, and `style` attributes in the same pass to match `doc.attr`.
        for a in doc.attrs(node) {
            if a.ns != NsKind::Svg {
                continue;
            }
            let local = doc.str(a.local);
            match local {
                "style" => {
                    if inline_style.is_none() {
                        inline_style = Some(doc.str(a.value));
                    }
                }
                "id" => {
                    if elem_id.is_none() {
                        elem_id = Some(doc.str(a.value));
                    }
                }
                "class" => {
                    if elem_class.is_none() {
                        elem_class = Some(doc.str(a.value));
                    }
                }
                _ => {
                    if let Some(id) = PropId::from_name(local) {
                        out.set_borrowed(id, doc.str(a.value));
                    }
                }
            }
        }

        let inline_style = inline_style.filter(|s| !s.trim().is_empty());
        if self.rules.is_empty() && inline_style.is_none() {
            return Ok(());
        }

        let out_mask = &mut out.mask;
        let out_vals = &mut out.vals;
        let matched_buf = &mut out.scratch.matched;
        let candidates_buf = &mut out.scratch.candidates;
        let owned_inline = &mut out.scratch.owned_inline;

        // 2 & 4. Matching `<style>` rules (inline stack buffer for up to 16 matches).
        let mut inline_matched = [0u32; INLINE_MATCHED_RULES];
        let mut inline_len = 0usize;
        let mut overflowed = false;
        if !self.rules.is_empty()
            && !self.index.is_empty()
            && let Some((_, tag)) = doc.element_tag(node)
        {
            let target = ElementKey {
                tag,
                id: elem_id,
                class: elem_class,
            };
            self.index
                .collect_candidates(target, candidates_buf, budget)?;
            if !candidates_buf.is_empty() {
                matched_buf.clear();
                for &idx in candidates_buf.as_slice() {
                    let rule = &self.rules[idx as usize];
                    if rule.selector.matches(doc, ancestors, target, budget)? {
                        budget.charge_css_work(rule.declarations.len())?;
                        if overflowed {
                            matched_buf.push(idx);
                        } else if inline_len < INLINE_MATCHED_RULES {
                            inline_matched[inline_len] = idx;
                            inline_len += 1;
                        } else {
                            matched_buf.extend_from_slice(&inline_matched);
                            matched_buf.push(idx);
                            overflowed = true;
                        }
                    }
                }
            }
        }
        let matched: &mut [u32] = if overflowed {
            matched_buf.as_mut_slice()
        } else {
            &mut inline_matched[..inline_len]
        };
        if matched.len() > 1 {
            // `source_order` is strictly unique per parsed rule (`0..self.rules.len()`).
            rune_core::sort::small_sort_unstable_by(matched, |&a, &b| {
                let ra = &self.rules[a as usize];
                let rb = &self.rules[b as usize];
                (ra.selector.specificity, ra.source_order)
                    < (rb.selector.specificity, rb.source_order)
            });
        }
        let matched: &[u32] = matched;

        let mut has_important_rule_decl = false;
        for &idx in matched {
            for d in &self.rules[idx as usize].declarations {
                if d.important {
                    has_important_rule_decl = true;
                } else if let Some(id) = d.prop {
                    set_slot(out_mask, out_vals, id, PropVal::Borrowed(&d.value));
                }
            }
        }

        // 3 & 5. Inline `style="..."` in one pass: `inline_important_mask` ensures an earlier
        // `!important` inline declaration is never overwritten by a later normal inline one or
        // by `!important` `<style>` rules in step 4.
        let mut inline_important_mask = 0u64;
        if let Some(s) = inline_style {
            check_inline_style_len(s)?;
            let mut local_budget = SheetBudget::default();
            let decl_count = if s.contains("/*") {
                strip_css_comments_into(s, owned_inline);
                let base = owned_inline.as_ptr().addr();
                visit_declarations(owned_inline.as_str(), true, &mut local_budget, |prop, val, important| {
                    if let Some(id) = PropId::from_name_ascii_case_insensitive(prop) {
                        let pval = PropVal::Owned {
                            start: (val.as_ptr().addr() - base) as u32,
                            len: val.len() as u32,
                        };
                        apply_inline_slot(
                            out_mask,
                            out_vals,
                            &mut inline_important_mask,
                            id,
                            pval,
                            important,
                        );
                    }
                })?
            } else {
                visit_declarations(s, true, &mut local_budget, |prop, val, important| {
                    if let Some(id) = PropId::from_name_ascii_case_insensitive(prop) {
                        apply_inline_slot(
                            out_mask,
                            out_vals,
                            &mut inline_important_mask,
                            id,
                            PropVal::Borrowed(val),
                            important,
                        );
                    }
                })?
            };
            budget.charge_inline_style(s.len(), decl_count)?;
        }

        // 4. `!important` `<style>` rules (unless overridden by `!important` inline style).
        if has_important_rule_decl {
            for &idx in matched {
                for d in &self.rules[idx as usize].declarations {
                    if d.important
                        && let Some(id) = d.prop
                        && inline_important_mask & id.bit() == 0
                    {
                        set_slot(out_mask, out_vals, id, PropVal::Borrowed(&d.value));
                    }
                }
            }
        }

        Ok(())
    }
}

#[cfg(test)]
mod index_tests {
    use super::{PropId, ResolvedProps, Stylesheet};
    use crate::compile::defs::ancestor_chain;
    use crate::limits::CompileBudget;
    use crate::xml::{NodeId, NsKind, XmlDoc};

    fn find_by_id(doc: &XmlDoc, want: &str) -> NodeId {
        (0..doc.nodes.len() as NodeId)
            .find(|&id| {
                matches!(doc.element_tag(id), Some((NsKind::Svg, _)))
                    && doc.attr(id, "id") == Some(want)
            })
            .expect("element with requested id")
    }

    #[test]
    fn duplicate_class_tokens_and_multi_class_selectors() {
        let svg = concat!(
            r##"<svg xmlns="http://www.w3.org/2000/svg"><style>"##,
            r##".a { fill: #111; } .a.b { stroke: #222; } .b { opacity: 0.5; }"##,
            r##"</style>"##,
            r##"<rect id="dup" class="a a"/>"##,
            r##"<rect id="both" class="b a b"/>"##,
            r##"<rect id="only_b" class="b"/>"##,
            "<rect id=\"ws\" class=\"  a\t\nb  \"/>",
            r##"<rect id="" class=""/>"##,
            r##"</svg>"##,
        );
        let mut budget = CompileBudget::root();
        let doc = XmlDoc::parse(svg, &mut budget).unwrap();
        let sheet = Stylesheet::from_doc(&doc, &mut budget).unwrap();

        let dup_anc = ancestor_chain(&doc, find_by_id(&doc, "dup"));
        let before = budget.css_match_work_used;
        let dup = sheet.resolve_props(&doc, &dup_anc, &mut budget).unwrap();
        // Each `"a"` token charges 1 lookup + 2 bucket entries (6 total, deduped to `[0, 1]`),
        // then `.a` matches (1 selector + 1 decl), `.a.b` misses (1 selector), `.b` is skipped.
        assert_eq!(budget.css_match_work_used - before, 9);
        assert_eq!(dup.get(PropId::Fill), Some("#111"));
        assert_eq!(dup.get(PropId::Stroke), None);
        assert_eq!(dup.get(PropId::Opacity), None);

        for id in ["both", "ws"] {
            let anc = ancestor_chain(&doc, find_by_id(&doc, id));
            let props = sheet.resolve_props(&doc, &anc, &mut budget).unwrap();
            assert_eq!(props.get(PropId::Fill), Some("#111"), "id={id}");
            assert_eq!(props.get(PropId::Stroke), Some("#222"), "id={id}");
            assert_eq!(props.get(PropId::Opacity), Some("0.5"), "id={id}");
        }

        let only_b_anc = ancestor_chain(&doc, find_by_id(&doc, "only_b"));
        let only_b = sheet.resolve_props(&doc, &only_b_anc, &mut budget).unwrap();
        assert_eq!(only_b.get(PropId::Fill), None);
        assert_eq!(only_b.get(PropId::Stroke), None);
        assert_eq!(only_b.get(PropId::Opacity), Some("0.5"));

        let empty_anc = ancestor_chain(&doc, find_by_id(&doc, ""));
        let before_empty = budget.css_match_work_used;
        let empty = sheet.resolve_props(&doc, &empty_anc, &mut budget).unwrap();
        assert_eq!(budget.css_match_work_used, before_empty);
        assert_eq!(empty.mask(), 0);
    }

    #[test]
    fn specificity_source_order_and_universal_buckets() {
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg"><style>
            * { fill: #000; stroke: #000; opacity: 0.1; color: #000; }
            #hero { fill: #f00; }
            #hero#other { fill: #999; }
            .c1 { fill: #0f0; stroke: #111; color: #111; }
            .c2 { stroke: #222; }
            rect { fill: #00f; stroke: #00f; opacity: 0.5; }
            .c1 { color: #333; }
            [data-k="v"] { visibility: hidden; }
        </style>
        <rect id="hero" class="c2 c1" data-k="v"/>
        <rect id="plain"/>
        <circle id="other"/>
        </svg>"##;
        let mut budget = CompileBudget::root();
        let doc = XmlDoc::parse(svg, &mut budget).unwrap();
        let sheet = Stylesheet::from_doc(&doc, &mut budget).unwrap();

        let hero_anc = ancestor_chain(&doc, find_by_id(&doc, "hero"));
        let hero = sheet.resolve_props(&doc, &hero_anc, &mut budget).unwrap();
        assert_eq!(hero.get(PropId::Fill), Some("#f00"));
        assert_eq!(hero.get(PropId::Stroke), Some("#222"));
        assert_eq!(hero.get(PropId::Color), Some("#333"));
        assert_eq!(hero.get(PropId::Opacity), Some("0.5"));
        assert_eq!(hero.get(PropId::Visibility), Some("hidden"));

        let plain_anc = ancestor_chain(&doc, find_by_id(&doc, "plain"));
        let plain = sheet.resolve_props(&doc, &plain_anc, &mut budget).unwrap();
        assert_eq!(plain.get(PropId::Fill), Some("#00f"));
        assert_eq!(plain.get(PropId::Stroke), Some("#00f"));
        assert_eq!(plain.get(PropId::Opacity), Some("0.5"));
        assert_eq!(plain.get(PropId::Color), Some("#000"));
        assert_eq!(plain.get(PropId::Visibility), None);

        let other_anc = ancestor_chain(&doc, find_by_id(&doc, "other"));
        let other = sheet.resolve_props(&doc, &other_anc, &mut budget).unwrap();
        assert_eq!(other.get(PropId::Fill), Some("#000"));
        assert_eq!(other.get(PropId::Opacity), Some("0.1"));
    }

    #[test]
    fn combinators_and_case_sensitivity() {
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg"><style>
            div > .a { fill: #101; }
            .p .c { stroke: #202; }
            Rect { fill: #bad; }
            rect { opacity: 0.4; }
            .Case { color: #303; }
            #MyId { visibility: collapse; }
        </style>
        <div><rect id="direct" class="a"/><g><rect id="nested" class="a"/></g></div>
        <g class="p"><g><rect id="desc" class="c"/></g></g>
        <rect id="no_anc" class="c"/>
        <Rect id="upper_tag" class="case"/>
        <rect id="myid" class="Case"/>
        <rect id="MyId"/>
        </svg>"##;
        let mut budget = CompileBudget::root();
        let doc = XmlDoc::parse(svg, &mut budget).unwrap();
        let sheet = Stylesheet::from_doc(&doc, &mut budget).unwrap();

        let direct = sheet
            .resolve_props(&doc, &ancestor_chain(&doc, find_by_id(&doc, "direct")), &mut budget)
            .unwrap();
        assert_eq!(direct.get(PropId::Fill), Some("#101"));
        assert_eq!(direct.get(PropId::Opacity), Some("0.4"));

        let nested = sheet
            .resolve_props(&doc, &ancestor_chain(&doc, find_by_id(&doc, "nested")), &mut budget)
            .unwrap();
        assert_eq!(nested.get(PropId::Fill), None);

        let desc = sheet
            .resolve_props(&doc, &ancestor_chain(&doc, find_by_id(&doc, "desc")), &mut budget)
            .unwrap();
        assert_eq!(desc.get(PropId::Stroke), Some("#202"));

        let no_anc = sheet
            .resolve_props(&doc, &ancestor_chain(&doc, find_by_id(&doc, "no_anc")), &mut budget)
            .unwrap();
        assert_eq!(no_anc.get(PropId::Stroke), None);

        let upper = sheet
            .resolve_props(&doc, &ancestor_chain(&doc, find_by_id(&doc, "upper_tag")), &mut budget)
            .unwrap();
        assert_eq!(upper.get(PropId::Fill), Some("#bad"));
        assert_eq!(upper.get(PropId::Opacity), None);
        assert_eq!(upper.get(PropId::Color), None);

        let lower_id = sheet
            .resolve_props(&doc, &ancestor_chain(&doc, find_by_id(&doc, "myid")), &mut budget)
            .unwrap();
        assert_eq!(lower_id.get(PropId::Color), Some("#303"));
        assert_eq!(lower_id.get(PropId::Visibility), None);

        let exact_id = sheet
            .resolve_props(&doc, &ancestor_chain(&doc, find_by_id(&doc, "MyId")), &mut budget)
            .unwrap();
        assert_eq!(exact_id.get(PropId::Visibility), Some("collapse"));
    }

    #[test]
    fn unsupported_selectors_are_skipped_and_props_preresolved() {
        let only_unsup = r##"<svg xmlns="http://www.w3.org/2000/svg"><style>
            rect:hover { fill: #f00; }
            .a::before { stroke: #0f0; }
            rect:nth-child(2) { opacity: 0.1; }
            :hover .a { color: #00f; }
        </style><rect id="t" class="a"/></svg>"##;
        let mut budget = CompileBudget::root();
        let doc = XmlDoc::parse(only_unsup, &mut budget).unwrap();
        let sheet = Stylesheet::from_doc(&doc, &mut budget).unwrap();
        assert_eq!(sheet.rules.len(), 4);
        assert!(sheet.index.is_empty());
        let props = sheet
            .resolve_props(&doc, &ancestor_chain(&doc, find_by_id(&doc, "t")), &mut budget)
            .unwrap();
        assert_eq!(props.mask(), 0);
        assert_eq!(budget.css_match_work_used, 0);

        let mixed = r##"<svg xmlns="http://www.w3.org/2000/svg"><style>
            rect:hover { fill: #f00; }
            .a { FILL: #0a0; unknown-prop: 123; *stroke: #00a !important; }
            .other { fill: #fff; }
        </style><rect id="t" class="a"/></svg>"##;
        let mut budget = CompileBudget::root();
        let doc = XmlDoc::parse(mixed, &mut budget).unwrap();
        let sheet = Stylesheet::from_doc(&doc, &mut budget).unwrap();
        assert_eq!(sheet.index.by_class.get("a").map(Vec::as_slice), Some([1u32].as_slice()));
        let decls = &sheet.rules[1].declarations;
        assert_eq!(decls.len(), 3);
        assert_eq!(decls[0].prop, Some(PropId::Fill));
        assert_eq!(decls[1].prop, None);
        assert_eq!(decls[2].prop, Some(PropId::Stroke));
        assert!(decls[2].important);
        let props = sheet
            .resolve_props(&doc, &ancestor_chain(&doc, find_by_id(&doc, "t")), &mut budget)
            .unwrap();
        assert_eq!(props.get(PropId::Fill), Some("#0a0"));
        assert_eq!(props.get(PropId::Stroke), Some("#00a"));
        // 1 class token lookup + 1 bucket entry + 1 selector match + 3 declarations.
        assert_eq!(budget.css_match_work_used, 6);

        let no_style = r##"<svg xmlns="http://www.w3.org/2000/svg" xmlns:x="urn:x">
            <rect id="r" fill="#111" x:style="fill:#bad" style="stroke:#222"/>
            <rect id="plain" fill="#333"/>
        </svg>"##;
        let mut budget = CompileBudget::root();
        let doc = XmlDoc::parse(no_style, &mut budget).unwrap();
        let sheet = Stylesheet::from_doc(&doc, &mut budget).unwrap();
        assert!(sheet.rules.is_empty());
        let r_props = sheet
            .resolve_props(&doc, &ancestor_chain(&doc, find_by_id(&doc, "r")), &mut budget)
            .unwrap();
        assert_eq!(r_props.get(PropId::Fill), Some("#111"));
        assert_eq!(r_props.get(PropId::Stroke), Some("#222"));
        let p_props = sheet
            .resolve_props(&doc, &ancestor_chain(&doc, find_by_id(&doc, "plain")), &mut budget)
            .unwrap();
        assert_eq!(p_props.get(PropId::Fill), Some("#333"));
    }

    #[test]
    fn repeated_class_tokens_exhaust_budget_and_clear_scratch() {
        let repeated = "a ".repeat(200);
        let misses = "x ".repeat(200);
        let svg = format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg"><style>#id {{ stroke: #111; }} .a {{ fill: #222; }} .a.b {{ opacity: 0.5; }}</style><rect id="id" class="{repeated}"/><rect id="miss" class="{misses}"/><rect id="ok" class="a"/></svg>"##
        );
        let mut budget = CompileBudget::root();
        let doc = XmlDoc::parse(&svg, &mut budget).unwrap();
        let sheet = Stylesheet::from_doc(&doc, &mut budget).unwrap();
        let heavy_anc = ancestor_chain(&doc, find_by_id(&doc, "id"));
        let miss_anc = ancestor_chain(&doc, find_by_id(&doc, "miss"));
        let ok_anc = ancestor_chain(&doc, find_by_id(&doc, "ok"));

        let mut props = ResolvedProps::new();
        sheet
            .resolve_props_into(&doc, &ok_anc, &mut budget, &mut props)
            .unwrap();
        assert_eq!(props.get(PropId::Fill), Some("#222"));

        // `by_id` (1) + 4 × (`"a"` lookup 1 + 2 bucket entries) = 13 > 12; aborts early and clears.
        let mut tight = CompileBudget::root();
        tight.max_css_match_work = 12;
        let err = sheet
            .resolve_props_into(&doc, &heavy_anc, &mut tight, &mut props)
            .expect_err("repeated matching class tokens must exhaust CSS work budget");
        assert!(err.as_str().contains("12"), "{err}");
        assert_eq!(tight.css_match_work_used, 13);
        assert!(props.scratch.candidates.is_empty());

        // Reuse succeeds once budget is available, repopulating `props.scratch.candidates`.
        let mut fresh = CompileBudget::root();
        sheet
            .resolve_props_into(&doc, &ok_anc, &mut fresh, &mut props)
            .unwrap();
        assert_eq!(props.get(PropId::Fill), Some("#222"));
        assert_eq!(props.get(PropId::Stroke), None);
        assert!(!props.scratch.candidates.is_empty());

        // Repeated missing class tokens are also charged before lookup (11th token exceeds 10).
        let mut tight_miss = CompileBudget::root();
        tight_miss.max_css_match_work = 10;
        let err = sheet
            .resolve_props_into(&doc, &miss_anc, &mut tight_miss, &mut props)
            .expect_err("repeated missing class tokens must exhaust CSS work budget");
        assert!(err.as_str().contains("10"), "{err}");
        assert_eq!(tight_miss.css_match_work_used, 11);
        assert!(props.scratch.candidates.is_empty());
    }
}
