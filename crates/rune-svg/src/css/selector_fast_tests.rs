//! Differential and linear-work tests for failed-state memoization in `Selector::matches`.

use crate::compile::defs::ancestor_chain;
use crate::limits::CompileBudget;
use crate::xml::{NodeId, XmlDoc};

use super::{Combinator, ElementKey, FailedMemo, Selector, matches_compound, prev_element_sibling};

fn element_key(doc: &XmlDoc, node: NodeId) -> ElementKey<'_> {
    let (_, tag) = doc.element_tag(node).expect("element node");
    ElementKey {
        tag,
        id: doc.attr(node, "id"),
        class: doc.attr(node, "class"),
    }
}

fn find_by_id(doc: &XmlDoc, want: &str) -> NodeId {
    (0..doc.nodes.len() as NodeId)
        .find(|&id| doc.element_tag(id).is_some() && doc.attr(id, "id") == Some(want))
        .expect("element with id")
}

fn ref_step(
    sel: &Selector,
    doc: &XmlDoc,
    ancestors: &[NodeId],
    p_idx: usize,
    anc_idx: usize,
    right_node: NodeId,
    budget: &mut CompileBudget,
) -> bool {
    let part = &sel.parts[p_idx];
    let ok = |cand_anc: usize, cand: NodeId, b: &mut CompileBudget| -> bool {
        if !matches_compound(doc, cand, part, b).expect("ref budget") {
            return false;
        }
        p_idx == 0 || ref_step(sel, doc, ancestors, p_idx - 1, cand_anc, cand, b)
    };
    match sel.combinators[p_idx] {
        Combinator::Child => anc_idx > 0 && ok(anc_idx - 1, ancestors[anc_idx - 1], budget),
        Combinator::Descendant => (0..anc_idx)
            .rev()
            .any(|idx| ok(idx, ancestors[idx], budget)),
        Combinator::AdjacentSibling => prev_element_sibling(doc, right_node, budget)
            .expect("ref budget")
            .is_some_and(|prev| ok(anc_idx, prev, budget)),
        Combinator::GeneralSibling => {
            let mut cur = prev_element_sibling(doc, right_node, budget).expect("ref budget");
            while let Some(prev) = cur {
                if ok(anc_idx, prev, budget) {
                    return true;
                }
                cur = prev_element_sibling(doc, prev, budget).expect("ref budget");
            }
            false
        }
    }
}

fn ref_matches(sel: &Selector, doc: &XmlDoc, ancestors: &[NodeId]) -> bool {
    let Some(&elem) = ancestors.last() else {
        return false;
    };
    let last = sel.parts.len() - 1;
    let mut budget = CompileBudget::root();
    if !matches_compound(doc, elem, &sel.parts[last], &mut budget).expect("ref budget") {
        return false;
    }
    last == 0 || ref_step(sel, doc, ancestors, last - 1, ancestors.len() - 1, elem, &mut budget)
}

fn next_u64(seed: &mut u64) -> u64 {
    let mut x = *seed;
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    *seed = x;
    x
}

fn build_random_svg(seed: &mut u64, depth: usize, out: &mut String) {
    let tags = ["g", "a", "rect"];
    let classes = ["", "c0", "c1", "c0 c1"];
    let count = if depth == 0 { 0 } else { 1 + (next_u64(seed) as usize % 3) };
    for _ in 0..count {
        if (next_u64(seed) & 3) == 0 {
            out.push('t');
        }
        let tag = tags[next_u64(seed) as usize % tags.len()];
        let cls = classes[next_u64(seed) as usize % classes.len()];
        out.push('<');
        out.push_str(tag);
        if !cls.is_empty() {
            out.push_str(" class=\"");
            out.push_str(cls);
            out.push('"');
        }
        if (next_u64(seed) & 7) == 0 {
            out.push_str(" data-k=\"v\"");
        }
        if depth > 1 && tag != "rect" && (next_u64(seed) & 1) == 1 {
            out.push('>');
            build_random_svg(seed, depth - 1, out);
            out.push_str("</");
            out.push_str(tag);
            out.push('>');
        } else {
            out.push_str("/>");
        }
    }
}

#[test]
fn mixed_combinators_and_randomized_trees_match_reference() {
    let atoms = ["g", "a", "rect", ".c0", ".c1", ".c0.c1", "[data-k=\"v\"]", "*"];
    let combs = [" ", " > ", " + ", " ~ "];
    let mut seed = 0x243f_6a88_85a3_08d3u64;

    for _ in 0..60 {
        let mut svg = String::from(r#"<svg xmlns="http://www.w3.org/2000/svg">"#);
        build_random_svg(&mut seed, 5, &mut svg);
        svg.push_str("</svg>");
        let mut parse_budget = CompileBudget::root();
        let doc = XmlDoc::parse(&svg, &mut parse_budget).expect("parse svg");
        let chains: Vec<(NodeId, Vec<NodeId>)> = (0..doc.nodes.len() as NodeId)
            .filter(|&id| doc.element_tag(id).is_some())
            .map(|id| (id, ancestor_chain(&doc, id)))
            .collect();

        for _ in 0..16 {
            let parts = 1 + (next_u64(&mut seed) as usize % 5);
            let mut raw = String::new();
            for p in 0..parts {
                if p > 0 {
                    raw.push_str(combs[next_u64(&mut seed) as usize % combs.len()]);
                }
                raw.push_str(atoms[next_u64(&mut seed) as usize % atoms.len()]);
                if (next_u64(&mut seed) & 15) == 0 {
                    raw.push_str(":first-child");
                }
            }
            let sel = Selector::parse(&raw).expect("parse").expect("some");
            for (id, anc) in &chains {
                let mut budget = CompileBudget::root();
                let got = sel
                    .matches(&doc, anc, element_key(&doc, *id), &mut budget)
                    .expect("match");
                let want = ref_matches(&sel, &doc, anc);
                assert_eq!(got, want, "sel={raw:?} node={id} svg={svg}");
            }
        }
    }
}

#[test]
fn deep_multi_descendant_scales_linearly_and_spills_past_inline_limits() {
    let depth = 90usize;
    let mut svg = String::from(r#"<svg xmlns="http://www.w3.org/2000/svg"><g class="root">"#);
    for _ in 0..depth {
        svg.push_str(r#"<g class="a b">"#);
    }
    svg.push_str(r#"<rect id="t"/>"#);
    for _ in 0..=depth {
        svg.push_str("</g>");
    }
    svg.push_str("</svg>");

    let mut parse_budget = CompileBudget::root();
    let doc = XmlDoc::parse(&svg, &mut parse_budget).expect("parse deep svg");
    let target = find_by_id(&doc, "t");
    let anc = ancestor_chain(&doc, target);
    let key = element_key(&doc, target);
    assert!(anc.len() > 70);

    let miss = Selector::parse(".missing .a .a .a .a rect").expect("parse").expect("some");
    let mut budget = CompileBudget::root();
    assert!(!miss.matches(&doc, &anc, key, &mut budget).expect("miss"));
    // Unmemoized backtracking visits C(90, 4) > 2.5M states; memoized DFS stays O(D * K).
    assert!(
        budget.css_match_work_used < anc.len() * miss.parts.len() * 4,
        "excessive work: {}",
        budget.css_match_work_used
    );

    let hit = Selector::parse(".root .a .b .a .b rect").expect("parse").expect("some");
    let mut hit_budget = CompileBudget::root();
    assert!(hit.matches(&doc, &anc, key, &mut hit_budget).expect("hit"));

    // Overlapping classes where a node matches both adjacent parts must still return true.
    let overlap = Selector::parse("svg > .root > .a .b .b rect").expect("parse").expect("some");
    let mut ov_budget = CompileBudget::root();
    assert!(overlap.matches(&doc, &anc, key, &mut ov_budget).expect("overlap"));

    // Exercise `p_idx >= FAILED_INLINE_PARTS` (16) spill with 20 parts (`<= 32` components).
    let mut long_sel = String::from(".missing");
    for _ in 0..18 {
        long_sel.push_str(" > .a");
    }
    long_sel.push_str(" > rect");
    let parsed_long = Selector::parse(&long_sel).expect("parse").expect("some");
    assert_eq!(parsed_long.parts.len(), 20);
    let mut long_budget = CompileBudget::root();
    assert!(!parsed_long.matches(&doc, &anc, key, &mut long_budget).expect("long"));
    assert!(long_budget.css_match_work_used < 64);

    // Tight budget must still reject remaining non-redundant work.
    let mut tight = CompileBudget::root();
    tight.max_css_match_work = 10;
    assert!(miss.matches(&doc, &anc, key, &mut tight).is_err());

    // Empty ancestor stack returns false without charging work.
    let mut empty_budget = CompileBudget::root();
    assert!(!miss.matches(&doc, &[], key, &mut empty_budget).expect("empty"));
    assert_eq!(empty_budget.css_match_work_used, 0);
}

#[test]
fn wide_general_sibling_scales_linearly_and_memo_spill_is_exact() {
    let siblings = 120usize;
    let mut svg = String::from(r#"<svg xmlns="http://www.w3.org/2000/svg"><g class="hit"/>"#);
    for i in 0..siblings {
        if i % 3 == 0 {
            svg.push('x');
        }
        svg.push_str(r#"<g class="s"/>"#);
    }
    svg.push_str(r#"<rect id="t"/></svg>"#);

    let mut parse_budget = CompileBudget::root();
    let doc = XmlDoc::parse(&svg, &mut parse_budget).expect("parse wide svg");
    let target = find_by_id(&doc, "t");
    let anc = ancestor_chain(&doc, target);
    let key = element_key(&doc, target);

    let miss = Selector::parse(".missing ~ .s ~ .s ~ .s ~ rect").expect("parse").expect("some");
    let mut budget = CompileBudget::root();
    assert!(!miss.matches(&doc, &anc, key, &mut budget).expect("miss"));
    assert!(
        budget.css_match_work_used < siblings * miss.parts.len() * 6,
        "excessive sibling work: {}",
        budget.css_match_work_used
    );

    let hit = Selector::parse(".hit ~ .s ~ .s ~ .s ~ rect").expect("parse").expect("some");
    let mut hit_budget = CompileBudget::root();
    assert!(hit.matches(&doc, &anc, key, &mut hit_budget).expect("hit"));

    let mut memo = FailedMemo::new();
    let synthetic: Vec<NodeId> = (0..70u32).collect();
    // Descendant/Child canonicalize sibling `right_node` onto `ancestors[anc_idx]` without spill.
    memo.mark(0, 63, 999, Combinator::Descendant, &synthetic);
    assert!(memo.contains(0, 63, 63, Combinator::Descendant, &synthetic));
    assert!(memo.contains(0, 63, 888, Combinator::Child, &synthetic));
    assert!(memo.spill.is_empty());

    // Sibling combinators preserve distinct `right_node` identities via spill.
    memo.mark(1, 5, 999, Combinator::GeneralSibling, &synthetic);
    assert!(memo.contains(1, 5, 999, Combinator::GeneralSibling, &synthetic));
    assert!(!memo.contains(1, 5, 5, Combinator::GeneralSibling, &synthetic));
    assert!(!memo.contains(1, 5, 998, Combinator::GeneralSibling, &synthetic));
    assert!(!memo.spill.is_empty());

    // Sibling spill and inline bits stay isolated across distinct `anc_idx` (e.g. under `<use>`).
    assert!(!memo.contains(1, 6, 999, Combinator::GeneralSibling, &synthetic));
    memo.mark(2, 1, 1, Combinator::GeneralSibling, &synthetic);
    assert!(memo.contains(2, 1, 1, Combinator::GeneralSibling, &synthetic));
    assert!(!memo.contains(2, 2, 1, Combinator::GeneralSibling, &synthetic));

    // Depth >= 64 and p_idx >= 16 spill cleanly without colliding with inline bits or depths.
    memo.mark(0, 64, 64, Combinator::Descendant, &synthetic);
    assert!(memo.contains(0, 64, 64, Combinator::Descendant, &synthetic));
    assert!(!memo.contains(0, 65, 64, Combinator::Descendant, &synthetic));
    assert!(!memo.contains(0, 0, 0, Combinator::Descendant, &synthetic));
    memo.mark(16, 2, 2, Combinator::Child, &synthetic);
    assert!(memo.contains(16, 2, 2, Combinator::Child, &synthetic));
    assert!(!memo.contains(0, 2, 2, Combinator::Child, &synthetic));
}

#[test]
fn use_shadow_ancestors_do_not_collide_across_depths() {
    let svg = r##"<svg xmlns="http://www.w3.org/2000/svg">
        <g class="m"/>
        <g class="p"/>
        <use id="u" class="x" href="#b"/>
        <g id="b" class="x"><rect id="r" width="10" height="10"/></g>
    </svg>"##;
    let mut parse_budget = CompileBudget::root();
    let doc = XmlDoc::parse(svg, &mut parse_budget).expect("parse use svg");
    let use_id = find_by_id(&doc, "u");
    let b_id = find_by_id(&doc, "b");
    let r_id = find_by_id(&doc, "r");
    let sel = Selector::parse(".x > .m + .p ~ .x rect").expect("parse").expect("some");

    let shadow_anc = [doc.root, use_id, b_id, r_id];
    let mut budget = CompileBudget::root();
    assert!(ref_matches(&sel, &doc, &shadow_anc));
    assert!(sel.matches(&doc, &shadow_anc, element_key(&doc, r_id), &mut budget).expect("shadow"));

    let direct_anc = [doc.root, b_id, r_id];
    let mut direct_budget = CompileBudget::root();
    assert!(!ref_matches(&sel, &doc, &direct_anc));
    assert!(!sel.matches(&doc, &direct_anc, element_key(&doc, r_id), &mut direct_budget).expect("direct"));
}
