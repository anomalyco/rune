//! SVG CSS cascade: `<style>` blocks, inline `style="..."`, presentation attributes,
//! `!important`, specificity ordering, and `inherit`/`initial`.

pub mod color;
pub(crate) mod parse;
pub(crate) mod selector;

use rune_core::HashMap as FxHashMap;

use crate::limits::{
    CompileBudget, MAX_TOTAL_INLINE_STYLE_BYTES, MAX_TOTAL_INLINE_STYLE_DECLARATIONS, SvgError,
};
use crate::xml::{NodeId, NsKind, XmlDoc};
use parse::{Declaration, SheetBudget, StyleRule, parse_inline_style, parse_stylesheet};

/// Parsed document stylesheet collected from all SVG `<style>` elements.
#[derive(Default)]
pub(crate) struct Stylesheet {
    pub(crate) rules: Vec<StyleRule>,
    pub(crate) total_inline_bytes: usize,
    pub(crate) total_inline_decls: usize,
}

impl Stylesheet {
    /// Collects and parses all `<style>` blocks in `doc` iteratively, plus validates combined
    /// source inline `style="..."` budgets across all elements.
    pub(crate) fn from_doc(doc: &XmlDoc, budget: &mut CompileBudget) -> Result<Self, SvgError> {
        let mut sheet = Self::default();
        let mut sheet_budget = SheetBudget::default();

        for id in 0..doc.nodes.len() as NodeId {
            if let Some((NsKind::Svg, tag)) = doc.element_tag(id) {
                if tag == "style" {
                    let is_css = doc
                        .attr(id, "type")
                        .is_none_or(|t| t.trim().is_empty() || t.trim().eq_ignore_ascii_case("text/css"));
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
                    let decls = parse_inline_style(inline)?;
                    sheet.total_inline_decls = sheet.total_inline_decls.saturating_add(decls.len());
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
    ///
    /// Cascade priority (lowest -> highest):
    /// 1. Presentation attributes on the element
    /// 2. Normal `<style>` rules sorted by `(specificity, source_order)`
    /// 3. Normal inline `style="..."` declarations
    /// 4. `!important` `<style>` rules sorted by `(specificity, source_order)`
    /// 5. `!important` inline `style="..."` declarations
    pub(crate) fn resolve_props(
        &self,
        doc: &XmlDoc,
        ancestors: &[NodeId],
        budget: &mut CompileBudget,
    ) -> Result<FxHashMap<Box<str>, Box<str>>, SvgError> {
        let mut props: FxHashMap<Box<str>, Box<str>> = FxHashMap::default();
        let Some(&node) = ancestors.last() else {
            return Ok(props);
        };

        // 1. Presentation attributes.
        for a in doc.attrs(node) {
            if a.ns != NsKind::Svg {
                continue;
            }
            let local = doc.str(a.local);
            if is_presentation_attr(local) {
                props.insert(local.into(), doc.str(a.value).into());
            }
        }

        // 2 & 4. Matching `<style>` rules.
        let mut matched: Vec<&StyleRule> = Vec::new();
        for rule in &self.rules {
            if rule.selector.matches(doc, ancestors, budget)? {
                budget.charge_css_work(rule.declarations.len())?;
                matched.push(rule);
            }
        }
        // `source_order` is strictly unique per parsed rule (`0..self.rules.len()`).
        rune_core::sort::small_sort_unstable_by(&mut matched, |a, b| {
            (a.selector.specificity, a.source_order) < (b.selector.specificity, b.source_order)
        });

        for rule in &matched {
            for d in &rule.declarations {
                if !d.important {
                    props.insert(d.property.clone(), d.value.clone());
                }
            }
        }

        // 3. Normal inline `style="..."`.
        let inline_decls: Vec<Declaration> = match doc.attr(node, "style") {
            Some(s) if !s.trim().is_empty() => {
                let decls = parse_inline_style(s)?;
                budget.charge_inline_style(s.len(), decls.len())?;
                decls
            }
            _ => Vec::new(),
        };
        for d in &inline_decls {
            if !d.important {
                props.insert(d.property.clone(), d.value.clone());
            }
        }

        // 4. `!important` `<style>` rules.
        for rule in &matched {
            for d in &rule.declarations {
                if d.important {
                    props.insert(d.property.clone(), d.value.clone());
                }
            }
        }

        // 5. `!important` inline `style="..."`.
        for d in &inline_decls {
            if d.important {
                props.insert(d.property.clone(), d.value.clone());
            }
        }

        Ok(props)
    }
}

/// Returns whether `attr` is an SVG presentation attribute participating in CSS cascade.
pub(crate) fn is_presentation_attr(attr: &str) -> bool {
    matches!(
        attr,
        "fill"
            | "fill-opacity"
            | "fill-rule"
            | "stroke"
            | "stroke-opacity"
            | "stroke-width"
            | "stroke-linecap"
            | "stroke-linejoin"
            | "stroke-miterlimit"
            | "stroke-dasharray"
            | "stroke-dashoffset"
            | "opacity"
            | "color"
            | "display"
            | "visibility"
            | "clip-path"
            | "clip-rule"
            | "mask"
            | "mask-type"
            | "filter"
            | "mix-blend-mode"
            | "isolation"
            | "paint-order"
            | "vector-effect"
            | "shape-rendering"
            | "stop-color"
            | "stop-opacity"
            | "flood-color"
            | "flood-opacity"
            | "marker"
            | "marker-start"
            | "marker-mid"
            | "marker-end"
            | "font-family"
            | "font-size"
            | "font-weight"
            | "font-style"
            | "text-anchor"
            | "dominant-baseline"
            | "letter-spacing"
            | "word-spacing"
            | "color-interpolation-filters"
            | "overflow"
    )
}