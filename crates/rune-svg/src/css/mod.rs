//! SVG CSS cascade: `<style>` blocks, inline `style="..."`, presentation attributes,
//! `!important`, specificity ordering, and `inherit`/`initial`.

pub mod color;
pub(crate) mod parse;
#[cfg(test)]
mod props_tests;
pub(crate) mod selector;

use crate::limits::{
    CompileBudget, MAX_TOTAL_INLINE_STYLE_BYTES, MAX_TOTAL_INLINE_STYLE_DECLARATIONS, SvgError,
};
use crate::xml::{NodeId, NsKind, XmlDoc};
use parse::{
    SheetBudget, StyleRule, check_inline_style_len, parse_stylesheet, strip_css_comments_into,
    validate_inline_style_budget, visit_declarations,
};

/// Upper bound on byte length of any known [`PropId`] name (`"color-interpolation-filters"` = 27).
const MAX_PROP_NAME_LEN: usize = 32;

/// Number of matched `<style>` rule indices stored inline on the stack before spilling to `Vec`.
const INLINE_MATCHED_RULES: usize = 16;

macro_rules! define_props {
    ($( $variant:ident = $idx:literal => $name:literal, )*) => {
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
            $( $variant = $idx, )*
        }

        impl PropId {
            /// Total number of presentation attributes in the closed cascade set.
            pub(crate) const COUNT: usize = Self::ALL.len();

            const ALL: &[Self] = &[ $( Self::$variant, )* ];

            /// Looks up an exact lowercase SVG presentation attribute or CSS property name.
            pub(crate) fn from_name(name: &str) -> Option<Self> {
                match name {
                    $( $name => Some(Self::$variant), )*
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
                    $( Self::$variant => $name, )*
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
}

const _: () = assert!(PropId::COUNT <= 64);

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
}

impl CssScratch {
    #[inline]
    const fn new() -> Self {
        Self {
            owned_inline: String::new(),
            matched: Vec::new(),
        }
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
    fn with_scratch(scratch: CssScratch) -> Self {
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

/// Parsed document stylesheet collected from all SVG `<style>` elements.
#[derive(Default)]
pub(crate) struct Stylesheet {
    pub(crate) rules: Vec<StyleRule>,
    pub(crate) total_inline_bytes: usize,
    pub(crate) total_inline_decls: usize,
}

impl Stylesheet {
    /// Collects and parses all `<style>` blocks in `doc` iteratively, plus validates combined
    /// source inline `style="..."` budgets across all elements without allocating declarations.
    pub(crate) fn from_doc(doc: &XmlDoc, budget: &mut CompileBudget) -> Result<Self, SvgError> {
        let mut sheet = Self::default();
        let mut sheet_budget = SheetBudget::default();
        let mut inline_budget = SheetBudget::default();
        let mut comment_buf = String::new();

        for id in 0..doc.nodes.len() as NodeId {
            if let Some((NsKind::Svg, tag)) = doc.element_tag(id) {
                if tag == "style" {
                    let is_css = doc.attr(id, "type").is_none_or(|t| {
                        t.trim().is_empty() || t.trim().eq_ignore_ascii_case("text/css")
                    });
                    if is_css {
                        let text = doc.collect_text(id, budget.max_bytes)?;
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

        // 1. Presentation attributes (XML local names are case-sensitive).
        for a in doc.attrs(node) {
            if a.ns != NsKind::Svg {
                continue;
            }
            if let Some(id) = PropId::from_name(doc.str(a.local)) {
                out.set_borrowed(id, doc.str(a.value));
            }
        }

        let out_mask = &mut out.mask;
        let out_vals = &mut out.vals;
        let matched_buf = &mut out.scratch.matched;
        let owned_inline = &mut out.scratch.owned_inline;

        // 2 & 4. Matching `<style>` rules (inline stack buffer for up to 16 matches).
        let mut inline_matched = [0u32; INLINE_MATCHED_RULES];
        let mut inline_len = 0usize;
        let mut overflowed = false;
        if !self.rules.is_empty() {
            matched_buf.clear();
            for (idx, rule) in self.rules.iter().enumerate() {
                if rule.selector.matches(doc, ancestors, budget)? {
                    budget.charge_css_work(rule.declarations.len())?;
                    let idx = idx as u32;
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
                } else if let Some(id) = PropId::from_name(&d.property) {
                    set_slot(out_mask, out_vals, id, PropVal::Borrowed(&d.value));
                }
            }
        }

        // 3 & 5. Inline `style="..."` in one pass: `inline_important_mask` ensures an earlier
        // `!important` inline declaration is never overwritten by a later normal inline one or
        // by `!important` `<style>` rules in step 4.
        let mut inline_important_mask = 0u64;
        if let Some(s) = doc.attr(node, "style")
            && !s.trim().is_empty()
        {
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
                        && let Some(id) = PropId::from_name(&d.property)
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
