use rune_svg::limits::{
    MAX_CSS_DECL_TERMS, MAX_CSS_DECLARATIONS, MAX_CSS_DESCENDANT_COMBINATORS,
    MAX_CSS_EXPANDED_DECLARATIONS, MAX_CSS_MATCH_BUDGET, MAX_CSS_SELECTOR_COMPONENTS,
    MAX_CSS_STYLE_BYTES, MAX_INLINE_STYLE_BYTES, MAX_INLINE_STYLE_DECLARATIONS,
    MAX_INLINE_STYLE_TERMS, MAX_SVG_HREF_CHAIN, MAX_SVG_RESOURCE_DEPTH, MAX_SVG_RESOURCE_REFS,
    MAX_SVG_TREF_BYTES, MAX_SVG_TREF_COUNT,
};
use crate::svg::{svg_rgba, svg_rgba_cover};

fn pixel_at(rgba: &[u8], w: u32, x: u32, y: u32) -> [u8; 4] {
    let i = ((y * w + x) * 4) as usize;
    [rgba[i], rgba[i + 1], rgba[i + 2], rgba[i + 3]]
}

fn b64(bytes: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = u32::from(chunk.get(1).copied().unwrap_or(0));
        let b2 = u32::from(chunk.get(2).copied().unwrap_or(0));
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(T[((n >> 18) & 63) as usize] as char);
        out.push(T[((n >> 12) & 63) as usize] as char);
        out.push(if chunk.len() > 1 { T[((n >> 6) & 63) as usize] as char } else { '=' });
        out.push(if chunk.len() > 2 { T[(n & 63) as usize] as char } else { '=' });
    }
    out
}

fn wrap_sub_svg(inner: &str) -> String {
    format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"><image width="8" height="8" href="data:image/svg+xml;base64,{}"/></svg>"#,
        b64(inner.as_bytes())
    )
}

fn make_mask_dag(levels: usize, extra_attrs: &str) -> String {
    let mut s = String::from(r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16"><defs>"##);
    s.push_str(&format!(
        r##"<mask id="m0" {extra_attrs}><rect width="16" height="16" fill="#fff"/></mask>"##
    ));
    for i in 1..=levels {
        let prev = i - 1;
        s.push_str(&format!(
            r##"<mask id="m{i}" {extra_attrs}><rect width="16" height="16" fill="#fff" mask="url(#m{prev})"/><rect width="16" height="16" fill="#fff" mask="url(#m{prev})"/></mask>"##
        ));
    }
    s.push_str(&format!(
        r##"</defs><rect width="16" height="16" fill="#00ff00" mask="url(#m{levels})"/></svg>"##
    ));
    s
}

#[test]
fn rejects_acyclic_mask_dags_chains_and_flat_dedup_bombs() {
    // OBB (default) and userSpaceOnUse 20-level binary DAGs (~2M instances).
    for (label, attrs) in [
        ("objectBoundingBox", ""),
        ("userSpaceOnUse", r#"maskUnits="userSpaceOnUse" maskContentUnits="userSpaceOnUse""#),
    ] {
        let svg = make_mask_dag(20, attrs);
        let err = svg_rgba(svg.as_bytes(), 8).expect_err(label);
        assert!(err.0.contains(&MAX_SVG_RESOURCE_REFS.to_string()), "{label}: {err}");
        assert!(svg_rgba_cover(svg.as_bytes(), 8).is_err(), "{label} cover");
    }

    // Linear <mask mask="url(#...)"> chain past MAX_SVG_RESOURCE_DEPTH.
    let mut chain = String::from(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"><defs><mask id="m0"><rect width="8" height="8" fill="#fff"/></mask>"##,
    );
    let depth = MAX_SVG_RESOURCE_DEPTH + 2;
    for i in 1..=depth {
        chain.push_str(&format!(
            r##"<mask id="m{i}" mask="url(#m{})"><rect width="8" height="8" fill="#fff"/></mask>"##,
            i - 1
        ));
    }
    chain.push_str(&format!(
        r##"</defs><rect width="8" height="8" fill="#0f0" mask="url(#m{depth})"/></svg>"##
    ));
    let err = svg_rgba(chain.as_bytes(), 8).expect_err("deep mask chain");
    assert!(err.0.contains(&MAX_SVG_RESOURCE_DEPTH.to_string()), "{err}");

    // Flat OBB mask repeated past MAX_SVG_RESOURCE_REFS (blocks O(R^2) collect_masks).
    let mut flat = String::from(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"><defs><mask id="m"><rect width="8" height="8" fill="#fff"/></mask></defs>"##,
    );
    for _ in 0..=MAX_SVG_RESOURCE_REFS {
        flat.push_str(r##"<rect width="1" height="1" mask="url(#m)"/>"##);
    }
    flat.push_str("</svg>");
    assert!(svg_rgba(flat.as_bytes(), 8).is_err(), "flat mask flood must fail");
}

#[test]
fn rejects_mask_dags_via_css_inline_style_inherit_and_duplicate_id_shadowing() {
    // 1. Assigned via <style> rules (including comment-split `u<!-- -->rl(...)`).
    let mut css_dag = String::from(r##"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"><style>"##);
    for i in 1..=16 {
        let prev = i - 1;
        css_dag.push_str(&format!(".c{i} {{ mask: u<!-- -->rl(#m{prev}); }}"));
    }
    css_dag.push_str(r##"</style><defs><mask id="m0"><rect width="8" height="8" fill="#fff"/></mask>"##);
    for i in 1..=16 {
        css_dag.push_str(&format!(
            r##"<mask id="m{i}"><rect class="c{i}" width="8" height="8"/><rect class="c{i}" width="8" height="8"/></mask>"##
        ));
    }
    css_dag.push_str(r##"</defs><rect width="8" height="8" fill="#0f0" mask="url(#m16)"/></svg>"##);
    assert!(svg_rgba(css_dag.as_bytes(), 8).is_err(), "CSS mask DAG must fail");

    // 2. Assigned via inline style with IE7 `*mask` hack and inline CSS comment.
    let mut inline_dag = String::from(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"><defs><mask id="m0"><rect width="8" height="8" fill="#fff"/></mask>"##,
    );
    for i in 1..=16 {
        let prev = i - 1;
        inline_dag.push_str(&format!(
            r##"<mask id="m{i}"><rect style="*mask:/*c*/url('#m{prev}')" width="8" height="8"/><rect style="mask: url(#m{prev}) !important" width="8" height="8"/></mask>"##
        ));
    }
    inline_dag.push_str(r##"</defs><rect width="8" height="8" style="mask:url(#m16)"/></svg>"##);
    assert!(svg_rgba(inline_dag.as_bytes(), 8).is_err(), "inline style mask DAG must fail");

    // 3. Amplified via `mask="inherit"` fan-out.
    let mut inh = String::from(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"><defs><mask id="m0"><rect width="8" height="8" fill="#fff"/></mask>"##,
    );
    for i in 1..=14 {
        let prev = i - 1;
        inh.push_str(&format!(
            r##"<mask id="m{i}"><g mask="url(#m{prev})"><rect mask="inherit" width="8" height="8"/></g></mask>"##
        ));
    }
    inh.push_str(r##"</defs><rect width="8" height="8" mask="url(#m14)"/></svg>"##);
    assert!(svg_rgba(inh.as_bytes(), 8).is_err(), "mask=inherit DAG must fail");

    // 4. Duplicate id shadowing (benign first, bomb last — matching usvg's last-wins doc.links)
    //    plus trailing bogus unknown tag with the same id.
    let mut dup = String::from(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"><defs><mask id="m0"><rect width="8" height="8" fill="#fff"/></mask>"##,
    );
    for i in 1..=16 {
        let prev = i - 1;
        dup.push_str(&format!(
            r##"<mask id="m{i}"><rect width="1" height="1"/></mask><mask id="m{i}"><rect mask="url(#m{prev})" width="8" height="8"/><rect mask="url(#m{prev})" width="8" height="8"/></mask><notAnSvgTag id="m{i}"/>"##
        ));
    }
    dup.push_str(r##"</defs><rect width="8" height="8" mask="url(#m16)"/></svg>"##);
    assert!(svg_rgba(dup.as_bytes(), 8).is_err(), "duplicate-id mask DAG must fail");
}

#[test]
fn rejects_acyclic_marker_dags_and_vertex_multiplication() {
    // 1. Nested marker DAG via marker-start + marker-end.
    let mut mk_dag = String::from(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16"><defs><marker id="k0"><rect width="1" height="1"/></marker>"##,
    );
    for i in 1..=16 {
        let prev = i - 1;
        mk_dag.push_str(&format!(
            r##"<marker id="k{i}"><line x1="0" y1="0" x2="4" y2="4" marker-start="url(#k{prev})" marker-end="url(#k{prev})"/></marker>"##
        ));
    }
    mk_dag.push_str(r##"</defs><path d="M0 0 L8 8" stroke="#000" marker-end="url(#k16)"/></svg>"##);
    assert!(svg_rgba(mk_dag.as_bytes(), 8).is_err(), "marker start/end DAG must fail");

    // 2. Nested marker DAG via inherited <g marker-start> + <use>.
    let mut inh_mk = String::from(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16"><defs><g id="pair"><line x1="0" y1="0" x2="1" y2="1"/><line x1="0" y1="0" x2="1" y2="1"/></g><marker id="k0"><rect width="1" height="1"/></marker>"##,
    );
    for i in 1..=14 {
        let prev = i - 1;
        inh_mk.push_str(&format!(
            r##"<marker id="k{i}"><g marker-start="url(#k{prev})"><use href="#pair"/></g></marker>"##
        ));
    }
    inh_mk.push_str(r##"</defs><g marker-start="url(#k14)"><use href="#pair"/></g></svg>"##);
    assert!(svg_rgba(inh_mk.as_bytes(), 8).is_err(), "inherited marker DAG must fail");

    // 3. Nested marker DAG via CSS `marker:` shorthand in <style>.
    let mut css_mk = String::from(r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16"><style>"##);
    for i in 1..=12 {
        let prev = i - 1;
        css_mk.push_str(&format!(".p{i} {{ marker: url(#k{prev}); }}"));
    }
    css_mk.push_str(r##"</style><defs><marker id="k0"><circle r="1"/></marker>"##);
    for i in 1..=12 {
        css_mk.push_str(&format!(r##"<marker id="k{i}"><path class="p{i}" d="M0 0 L1 1 L2 2"/></marker>"##));
    }
    css_mk.push_str(r##"</defs><path class="p12" d="M0 0 L4 4 L8 8"/></svg>"##);
    assert!(svg_rgba(css_mk.as_bytes(), 8).is_err(), "CSS marker shorthand DAG must fail");

    // 4. Flat marker-mid with implicit repeated coordinates (> MAX_SVG_RESOURCE_REFS).
    let mut d = String::from("M0 0");
    for i in 1..=(MAX_SVG_RESOURCE_REFS + 50) {
        d.push_str(&format!(" {i} 1"));
    }
    let flat_path = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"><defs><marker id="k"><rect width="1" height="1"/></marker></defs><path d="{d}" marker-mid="url(#k)"/></svg>"##
    );
    assert!(svg_rgba(flat_path.as_bytes(), 8).is_err(), "implicit-L marker-mid flood must fail");

    // 5. Flat marker-mid with packed arc flags (`a1 1 0 011 1`, 4 cubics per arc).
    let arcs = "a1 1 0 011 1".repeat(MAX_SVG_RESOURCE_REFS / 4 + 20);
    let arc_svg = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"><defs><marker id="k"><rect width="1" height="1"/></marker></defs><path d="M0 0 {arcs}" marker-mid="url(#k)"/></svg>"##
    );
    assert!(svg_rgba(arc_svg.as_bytes(), 8).is_err(), "packed-arc marker-mid flood must fail");

    // 6. Flat marker-mid on <polyline>.
    let pts = "1,1 ".repeat(MAX_SVG_RESOURCE_REFS + 10);
    let poly_svg = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"><defs><marker id="k"><rect width="1" height="1"/></marker></defs><polyline points="{pts}" marker-mid="url(#k)"/></svg>"##
    );
    assert!(svg_rgba(poly_svg.as_bytes(), 8).is_err(), "polyline marker-mid flood must fail");
}

#[test]
fn rejects_clip_pattern_filter_cross_resource_dags_and_svg2_href_precedence() {
    // 1. Nested <clipPath> DAG.
    let mut clip = String::from(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"><defs><clipPath id="c0" clipPathUnits="objectBoundingBox"><rect width="1" height="1"/></clipPath>"##,
    );
    for i in 1..=16 {
        let prev = i - 1;
        clip.push_str(&format!(
            r##"<clipPath id="c{i}" clipPathUnits="objectBoundingBox"><rect clip-path="url(#c{prev})" width="1" height="1"/><rect clip-path="url(#c{prev})" width="1" height="1"/></clipPath>"##
        ));
    }
    clip.push_str(r##"</defs><rect width="8" height="8" clip-path="url(#c16)"/></svg>"##);
    assert!(svg_rgba(clip.as_bytes(), 8).is_err(), "clipPath DAG must fail");

    // 2. Nested <pattern> DAG via inherited fill + empty template forwarding.
    let mut pat = String::from(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"><defs><pattern id="p0" width="2" height="2" patternUnits="userSpaceOnUse"><rect width="1" height="1"/></pattern>"##,
    );
    for i in 1..=16 {
        let prev = i - 1;
        pat.push_str(&format!(
            r##"<pattern id="p{i}_src" width="2" height="2" patternUnits="userSpaceOnUse"><g fill="url(#p{prev})"><rect width="1" height="1"/><rect width="1" height="1"/></g></pattern><pattern id="p{i}" href="#p{i}_src"/>"##
        ));
    }
    pat.push_str(r##"</defs><rect width="8" height="8" fill="url(#p16)"/></svg>"##);
    assert!(svg_rgba(pat.as_bytes(), 8).is_err(), "pattern template DAG must fail");

    // 3. Nested <filter> + <feImage> DAG.
    let mut flt = String::from(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"><defs><g id="g0"><rect width="2" height="2" fill="#f00"/></g>"##,
    );
    for i in 1..=16 {
        let prev = i - 1;
        flt.push_str(&format!(
            r##"<filter id="f{i}"><feImage href="#g{prev}"/></filter><g id="g{i}"><rect width="2" height="2" filter="url(#f{i})"/><rect width="2" height="2" filter="url(#f{i})"/></g>"##
        ));
    }
    flt.push_str(r##"</defs><rect width="8" height="8" filter="url(#f16)"/></svg>"##);
    assert!(svg_rgba(flt.as_bytes(), 8).is_err(), "filter feImage DAG must fail");

    // 4. CSS filter function list flood.
    let blurs = "blur(1px) ".repeat(MAX_SVG_RESOURCE_REFS + 10);
    let blur_svg = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"><rect width="8" height="8" filter="{blurs}"/></svg>"##
    );
    assert!(svg_rgba(blur_svg.as_bytes(), 8).is_err(), "filter function flood must fail");

    // 5. Alternating <mask> <-> <pattern> cross-resource DAG.
    let mut cross = String::from(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"><defs><mask id="m0"><rect width="8" height="8" fill="#fff"/></mask>"##,
    );
    for i in 1..=14 {
        let prev = i - 1;
        if i % 2 == 1 {
            cross.push_str(&format!(
                r##"<pattern id="p{i}" width="4" height="4" patternUnits="userSpaceOnUse"><rect width="4" height="4" mask="url(#m{prev})"/><rect width="4" height="4" mask="url(#m{prev})"/></pattern>"##
            ));
        } else {
            cross.push_str(&format!(
                r##"<mask id="m{i}"><rect width="8" height="8" fill="url(#p{prev})"/><rect width="8" height="8" fill="url(#p{prev})"/></mask>"##
            ));
        }
    }
    cross.push_str(r##"</defs><rect width="8" height="8" mask="url(#m14)"/></svg>"##);
    assert!(svg_rgba(cross.as_bytes(), 8).is_err(), "cross-resource DAG must fail");

    // 6. Long <linearGradient> href chain past MAX_SVG_HREF_CHAIN.
    let mut grad = String::from(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"><defs><linearGradient id="lg0"><stop offset="0" stop-color="#0f0"/></linearGradient>"##,
    );
    for i in 1..=(MAX_SVG_HREF_CHAIN + 2) {
        grad.push_str(&format!(r##"<linearGradient id="lg{i}" href="#lg{}"/>"##, i - 1));
    }
    grad.push_str(&format!(
        r##"</defs><rect width="8" height="8" fill="url(#lg{})"/></svg>"##,
        MAX_SVG_HREF_CHAIN + 2
    ));
    assert!(svg_rgba(grad.as_bytes(), 8).is_err(), "long gradient href chain must fail");

    // 7. SVG 2 `href` precedence: `xlink:href="#safe" href="#bomb"` follows `#bomb`.
    let mut prec = String::from(
        r##"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" width="8" height="8"><defs><rect id="safe" width="1" height="1"/><rect id="u0" width="1" height="1"/>"##,
    );
    for i in 1..=20 {
        let prev = i - 1;
        prec.push_str(&format!(
            r##"<g id="u{i}"><use xlink:href="#safe" href="#u{prev}"/><use xlink:href="#safe" href="#u{prev}"/></g>"##
        ));
    }
    prec.push_str(r##"</defs><use xlink:href="#safe" href="#u20"/></svg>"##);
    assert!(svg_rgba(prec.as_bytes(), 8).is_err(), "SVG 2 unprefixed href bomb must fail");
}

#[test]
fn rejects_css_descendant_backtracking_and_long_selector_chains() {
    // 1. Exceeds MAX_CSS_DESCENDANT_COMBINATORS directly (including comment-split whitespace).
    let chain = " g<!-- -->".repeat(MAX_CSS_DESCENDANT_COMBINATORS + 2);
    let deep_g = format!("{}{}{}", "<g>".repeat(35), "<rect width=\"4\" height=\"4\"/>", "</g>".repeat(35));
    let svg = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"><style>z{chain} {{ fill: #f00; }}</style>{deep_g}</svg>"##
    );
    let err = svg_rgba(svg.as_bytes(), 8).expect_err("many descendant combinators");
    assert!(err.0.contains(&MAX_CSS_DESCENDANT_COMBINATORS.to_string()), "{err}");

    // 2. Low combinator count (k=3) on deep tree (depth=300): failure-memoized matching (#11811)
    //    evaluates this in O(|parts| * depth) (~135k work) instead of C(300,3) backtracking, so the
    //    valid SVG renders with its default black fill (unmatched `z`).
    let g300 = format!("{}{}{}", "<g>".repeat(300), "<rect width=\"4\" height=\"4\"/>", "</g>".repeat(300));
    let low_k = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"><style>z g g g {{ fill: #f00; }}</style>{g300}</svg>"##
    );
    let (w, h, px) = svg_rgba(low_k.as_bytes(), 8).expect("k=3 depth=300 memoized matching");
    assert_eq!((w, h), (8, 8));
    assert_eq!(pixel_at(&px, w, 0, 0), [0, 0, 0, 255]);

    // 2b. Maximum allowed descendant chain (k=6 == MAX_CSS_DESCENDANT_COMBINATORS) on depth=40 also
    //     completes in polynomial work (~4.4k vs C(41,7) unmemoized) without matching `z`.
    let max_k_chain = " g".repeat(MAX_CSS_DESCENDANT_COMBINATORS);
    let g40 = format!("{}{}{}", "<g>".repeat(40), "<rect width=\"4\" height=\"4\"/>", "</g>".repeat(40));
    let max_k = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"><style>z{max_k_chain} {{ fill: #f00; }}</style>{g40}</svg>"##
    );
    let (w, h, px) = svg_rgba(max_k.as_bytes(), 8).expect("k=6 depth=40 memoized matching");
    assert_eq!((w, h), (8, 8));
    assert_eq!(pixel_at(&px, w, 0, 0), [0, 0, 0, 255]);

    // 3. Moderate combinator count (k=7) exceeds MAX_CSS_DESCENDANT_COMBINATORS (6) at parse time.
    let g30 = format!("{}{}{}", "<g>".repeat(30), "<rect width=\"4\" height=\"4\"/>", "</g>".repeat(30));
    let mod_k = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"><style>z g g g g g g g {{ fill: #f00; }}</style>{g30}</svg>"##
    );
    let err = svg_rgba(mod_k.as_bytes(), 8).expect_err("k=7 descendant chain exceeds cap");
    assert!(err.0.contains(&MAX_CSS_DESCENDANT_COMBINATORS.to_string()), "{err}");

    // 3b. MAX_CSS_MATCH_BUDGET remains actively enforced when cumulative memoized work exceeds it:
    //     500 distinct k=3 rules (< 1,024 rules, 5,405 B < 64 KiB, 1 decl, 500 expanded decls) on
    //     depth=60 plus 100 sibling `<g/>` leaves (depth 61 < 512, 325 max nodes < 100,000, within
    //     the 64-deep inline memo bitset) require ~11.8M work units and abort at > 4M.
    let many_rules = (0..500).map(|i| format!("z{i} g g g")).collect::<Vec<_>>().join(",");
    let deep_fan = format!(
        "{}{}{}{}",
        "<g>".repeat(60),
        "<g/>".repeat(100),
        "<rect width=\"4\" height=\"4\"/>",
        "</g>".repeat(60)
    );
    let budget_svg = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"><style>{many_rules} {{ fill: #f00; }}</style>{deep_fan}</svg>"##
    );
    let err = svg_rgba(budget_svg.as_bytes(), 8).expect_err("cumulative memoized CSS work");
    assert!(err.0.contains(&MAX_CSS_MATCH_BUDGET.to_string()), "{err}");

    // 4. Child-combinator chain past MAX_CSS_SELECTOR_COMPONENTS.
    let child_chain = (0..=MAX_CSS_SELECTOR_COMPONENTS).map(|_| "g").collect::<Vec<_>>().join(" > ");
    let child_svg = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"><style>{child_chain} {{ fill: #f00; }}</style><rect width="4" height="4"/></svg>"##
    );
    assert!(svg_rgba(child_svg.as_bytes(), 8).is_err(), "excessive selector components must fail");
}

#[test]
fn rejects_css_style_and_inline_style_quadratic_declaration_bombs() {
    // 1. Oversized <style> block (> 64 KiB, split across comments).
    let big_css = "/*x*/".repeat(MAX_CSS_STYLE_BYTES / 5 + 10);
    let big_style = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"><style>{big_css}<!-- s -->a{{fill:red}}</style><rect width="4" height="4"/></svg>"##
    );
    assert!(svg_rgba(big_style.as_bytes(), 8).is_err(), "oversized <style> must fail");

    // 2. Long <style> declaration list (triggers O(n^2) gen_text_pos in simplecss).
    let many_decls = "fill:red;".repeat(MAX_CSS_DECLARATIONS + 10);
    let decl_svg = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"><style>rect{{{many_decls}}}</style><rect width="4" height="4"/></svg>"##
    );
    assert!(svg_rgba(decl_svg.as_bytes(), 8).is_err(), "long <style> decl list must fail");

    // 3. Comma-selector declaration cloning amplification.
    let sels = vec!["a"; 200].join(",");
    let decls = "fill:red;".repeat(MAX_CSS_EXPANDED_DECLARATIONS / 200 + 5);
    let clone_svg = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"><style>{sels}{{{decls}}}</style><rect width="4" height="4"/></svg>"##
    );
    assert!(svg_rgba(clone_svg.as_bytes(), 8).is_err(), "comma-selector cloning must fail");

    // 4. Single-declaration unitless numeric term list (`stroke-dasharray: 1 1 1 ...`).
    let nums = "1 ".repeat(MAX_CSS_DECL_TERMS + 20);
    let term_svg = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"><style>rect{{stroke-dasharray:{nums};}}</style><rect width="4" height="4"/></svg>"##
    );
    assert!(svg_rgba(term_svg.as_bytes(), 8).is_err(), "long numeric term list must fail");

    // 5. Malformed `@` and `{!}` storms inside <style>.
    for storm in ["@".repeat(12_000), "{!}".repeat(10_000)] {
        let s = format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"><style>{storm}</style><rect width="4" height="4"/></svg>"##
        );
        assert!(svg_rgba(s.as_bytes(), 8).is_err(), "malformed CSS storm must fail");
    }

    // 6. Oversized inline style bytes, declaration count, and numeric term count.
    let big_inline = "a".repeat(MAX_INLINE_STYLE_BYTES + 10);
    let s_bytes = format!(r##"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"><rect width="4" height="4" style="fill:{big_inline}"/></svg>"##);
    assert!(svg_rgba(s_bytes.as_bytes(), 8).is_err(), "oversized inline style must fail");

    let many_inline = "fill:red;".repeat(MAX_INLINE_STYLE_DECLARATIONS + 5);
    let s_decls = format!(r##"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"><rect width="4" height="4" style="{many_inline}"/></svg>"##);
    assert!(svg_rgba(s_decls.as_bytes(), 8).is_err(), "long inline decl list must fail");

    // Namespaced attribute preceding unprefixed `style="..."` must not shadow inline style checks.
    let shadowed = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" xmlns:x="urn:x" width="8" height="8"><rect width="4" height="4" x:style="fill:green" style="{many_inline}"/></svg>"##
    );
    assert!(svg_rgba(shadowed.as_bytes(), 8).is_err(), "x:style must not shadow style bomb");

    let inline_nums = "1 ".repeat(MAX_INLINE_STYLE_TERMS + 10);
    let s_terms = format!(r##"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"><rect width="4" height="4" style="stroke-dasharray:{inline_nums}"/></svg>"##);
    assert!(svg_rgba(s_terms.as_bytes(), 8).is_err(), "long inline term list must fail");

    // 7. <use>-amplified inline style scan cost.
    let medium_inline = "fill:red;".repeat(100); // ~900 bytes, scan_bytes ~45k per instance
    let mut use_style = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"><defs><rect id="r" width="1" height="1" style="{medium_inline}"/></defs>"##
    );
    for _ in 0..500 {
        use_style.push_str(r##"<use href="#r"/>"##);
    }
    use_style.push_str("</svg>");
    assert!(svg_rgba(use_style.as_bytes(), 8).is_err(), "use-amplified inline style must fail");
}

#[test]
fn rejects_tref_and_use_text_amplification_and_sub_svg_vectors() {
    // 1. Direct <tref> byte amplification (> MAX_SVG_TREF_BYTES).
    let payload = "A".repeat(8192);
    let count = MAX_SVG_TREF_BYTES / 8192 + 2;
    let trefs = r##"<tref xlink:href="#src"/>"##.repeat(count);
    let tref_svg = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" width="8" height="8"><defs><text id="src">{payload}</text></defs><text><tspan>{trefs}</tspan></text><rect width="8" height="8" fill="#0f0"/></svg>"##
    );
    let err = svg_rgba(tref_svg.as_bytes(), 8).expect_err("tref byte bomb");
    assert!(err.0.contains("tref"), "{err}");

    // 2. <tref> amplified through <use>.
    let uses = r##"<use href="#t"/>"##.repeat(40);
    let use_tref = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"><defs><text id="src">{payload}</text><text id="t"><tref href="#src"/></text></defs>{uses}<rect width="8" height="8"/></svg>"##
    );
    assert!(svg_rgba(use_tref.as_bytes(), 8).is_err(), "use-amplified tref must fail");

    // 3. Exact MAX_SVG_TREF_COUNT (256) boundary: 256 passes, 257 fails even with missing targets.
    assert_eq!(MAX_SVG_TREF_COUNT, 256, "MAX_SVG_TREF_COUNT security contract must remain 256");
    let at_cap_trefs = r##"<tref href="#missing"/>"##.repeat(MAX_SVG_TREF_COUNT);
    let at_cap_svg = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"><text>{at_cap_trefs}</text><rect width="8" height="8" fill="#0f0"/></svg>"##
    );
    assert!(svg_rgba(at_cap_svg.as_bytes(), 8).is_ok(), "exactly 256 <tref> elements must succeed");

    let over_cap_trefs = r##"<tref href="#missing"/>"##.repeat(MAX_SVG_TREF_COUNT + 1);
    let count_svg = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"><text>{over_cap_trefs}</text><rect width="8" height="8"/></svg>"##
    );
    assert!(svg_rgba(count_svg.as_bytes(), 8).is_err(), "257 <tref> elements must fail");

    // 4. <use>-amplified plain <text> inside embedded data:image/svg+xml (> 256 KiB sub-SVG cap).
    let sub_text = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"><defs><text id="big">{payload}</text></defs>{}<rect width="8" height="8"/></svg>"##,
        r##"<use href="#big"/>"##.repeat(40)
    );
    assert!(svg_rgba(wrap_sub_svg(&sub_text).as_bytes(), 8).is_err(), "sub-SVG use-text bomb must fail");

    // 5. Embedded data:image/svg+xml sub-SVG carrying a <mask> DAG bomb or CSS backtracking bomb.
    let sub_mask = wrap_sub_svg(&make_mask_dag(16, ""));
    assert!(svg_rgba(sub_mask.as_bytes(), 8).is_err(), "sub-SVG mask DAG must fail");

    let sub_css = wrap_sub_svg(&format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"><style>z {} {{ fill: red; }}</style><rect width="4" height="4"/></svg>"##,
        "g ".repeat(12)
    ));
    assert!(svg_rgba(sub_css.as_bytes(), 8).is_err(), "sub-SVG CSS backtracking must fail");
}

#[test]
fn valid_svgs_with_masks_markers_styles_tref_and_crisp_edges_still_render() {
    // 1. Valid 2-level nested mask (OBB + userSpaceOnUse) assigned via <style> and inline style.
    let mask_svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16">
        <style>
            @media screen { .unused { fill: blue; } }
            .card rect.target { mask: url(#outer); }
        </style>
        <defs>
            <mask id="inner" maskUnits="userSpaceOnUse" maskContentUnits="userSpaceOnUse">
                <rect x="0" y="0" width="8" height="16" fill="#ffffff"/>
            </mask>
            <mask id="outer">
                <rect x="0" y="0" width="16" height="16" fill="#ffffff" style="mask: url(#inner)"/>
            </mask>
        </defs>
        <g class="card"><rect class="target" width="16" height="16" fill="#00ff00"/></g>
    </svg>"##;
    let (w, h, rgba) = svg_rgba(mask_svg, 16).expect("valid nested mask SVG");
    assert_eq!((w, h), (16, 16));
    assert_eq!(pixel_at(&rgba, 16, 4, 8), [0, 255, 0, 255]);
    assert_eq!(pixel_at(&rgba, 16, 12, 8)[3], 0);

    // 2. Valid markers (start, mid, end + CSS marker shorthand).
    let marker_svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16">
        <style>.arrow { marker-end: url(#tip); }</style>
        <defs>
            <marker id="dot" markerWidth="4" markerHeight="4" refX="2" refY="2">
                <rect width="4" height="4" fill="#ff0000"/>
            </marker>
            <marker id="tip" markerWidth="4" markerHeight="4" refX="2" refY="2">
                <rect width="4" height="4" fill="#0000ff"/>
            </marker>
        </defs>
        <path class="arrow" d="M2 8 L8 8 L14 8" stroke="#00ff00" stroke-width="2"
              marker-start="url(#dot)" marker-mid="url(#dot)"/>
    </svg>"##;
    let (_, _, rgba) = svg_rgba(marker_svg, 16).expect("valid marker SVG");
    assert_eq!(pixel_at(&rgba, 16, 2, 8), [255, 0, 0, 255]);
    assert_eq!(pixel_at(&rgba, 16, 8, 8), [255, 0, 0, 255]);
    assert_eq!(pixel_at(&rgba, 16, 14, 8), [0, 0, 255, 255]);

    // 3. Valid clipPath, pattern, filter (blur + feImage), gradient href chain, small <tref>,
    //    non-CSS <style type="text/xsl">, and shape-rendering="crispEdges".
    let rich_svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16">
        <style type="text/xsl">this is not css {{{{{ @@@@@</style>
        <defs>
            <linearGradient id="g0"><stop offset="0" stop-color="#00ff00"/></linearGradient>
            <linearGradient id="g1" href="#g0"/>
            <clipPath id="cp"><rect width="16" height="16"/></clipPath>
            <pattern id="pat" width="4" height="4" patternUnits="userSpaceOnUse">
                <rect width="4" height="4" fill="url(#g1)"/>
            </pattern>
            <rect id="src" width="4" height="4" fill="#00ff00"/>
            <filter id="flt"><feImage href="#src"/></filter>
            <text id="lbl">Hello</text>
        </defs>
        <text><tref href="#lbl"/></text>
        <rect width="16" height="16" fill="url(#pat)" clip-path="url(#cp)" shape-rendering="crispEdges"/>
        <rect width="4" height="4" filter="url(#flt)"/>
    </svg>"##;
    let (_, _, rgba) = svg_rgba(rich_svg, 16).expect("valid rich SVG");
    assert_eq!(pixel_at(&rgba, 16, 8, 8), [0, 255, 0, 255]);

    // 4. Deep valid SVG (400 nested <g>) with simple class selector stays valid.
    let deep_ok = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"><style>.root .leaf {{ fill: #00ff00; }}</style><g class="root">{}{}{}</g></svg>"##,
        "<g>".repeat(399),
        r##"<rect class="leaf" width="8" height="8"/>"##,
        "</g>".repeat(399)
    );
    let (_, _, rgba) = svg_rgba(deep_ok.as_bytes(), 8).expect("deep SVG with 1-descendant selector");
    assert_eq!(pixel_at(&rgba, 8, 4, 4), [0, 255, 0, 255]);
}

#[test]
fn compiled_svg_cache_hits_across_resizes_and_clears_on_rest() {
    let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="32" height="32"><rect width="32" height="32" fill="#2288ff"/></svg>"##;
    let limits = crate::ImageLimits::new();
    let opts = super::build_options(
        limits,
        true,
        #[cfg(feature = "svg-text")]
        None,
    );
    let key = super::CompiledSvgKey {
        bytes_hash: *rune_core::blake3::hash(svg).as_bytes(),
        fonts_hash: [0u8; 32],
        bytes_len: svg.len(),
        max_side: limits.max_side(),
        max_pixels: limits.max_pixels(),
        max_alloc_bytes: limits.max_alloc(),
        decode_rasters: true,
    };

    // Exercise an isolated local `CompiledSvgCache` so concurrent tests cannot race global state.
    let mut cache = super::CompiledSvgCache::default();
    assert!(cache.get(key).is_none());
    let compiled = std::sync::Arc::new(rune_svg::compile_svg(svg, &opts).expect("compile"));
    cache.insert(key, std::sync::Arc::clone(&compiled));
    assert_eq!(cache.entries.len(), 1);
    assert!(cache.total_bytes >= compiled.estimated_bytes());

    for px in [32u32, 64, 128] {
        let hit = cache.get(key).expect("compiled SVG cache hit across resize");
        assert!(std::sync::Arc::ptr_eq(&hit, &compiled));
        let (w, h, _, _) = rune_svg::render_compiled_svg_pixmap(&hit, px, &opts).expect("render");
        assert_eq!((w, h), (px, px));
    }
    assert_eq!(cache.hits, 3);

    // Entry-count cap evicts least-recently-used keys.
    for i in 0..super::MAX_COMPILED_SVG_ENTRIES + 8 {
        let mut k = key;
        k.bytes_len = i + 1000;
        cache.insert(k, std::sync::Arc::clone(&compiled));
    }
    assert!(cache.entries.len() <= super::MAX_COMPILED_SVG_ENTRIES);
    assert!(cache.total_bytes <= super::MAX_COMPILED_SVG_BYTES);

    cache.clear();
    assert_eq!(cache.entries.len(), 0);
    assert_eq!(cache.total_bytes, 0);
}
