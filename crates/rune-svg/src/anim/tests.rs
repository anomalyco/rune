//! Unit and pixel-level render tests for declarative SMIL and CSS `@keyframes` SVG animations.

use std::fmt::Write;
use std::time::Duration;

use crate::{
    CompiledSvg, RenderOptions, SampleOptions, SvgOptions, SvgTimeline,
    render_compiled_svg_pixmap_at,
};

use super::{MAX_ANIM_KEYFRAMES, MAX_ANIM_TRACKS, MAX_CSS_KEYFRAMES_RULES};

fn assert_send_sync<T: Send + Sync>() {}

fn compile(svg: &str) -> CompiledSvg {
    CompiledSvg::parse(svg.as_bytes(), &SvgOptions::default()).expect("SVG should compile")
}

fn render_px(doc: &CompiledSvg, ms: u64, size: u32) -> Vec<u8> {
    let opts = RenderOptions {
        target_px: [size, size],
        ..RenderOptions::default()
    };
    let (w, h, rgba) = doc
        .render_rgba_at(Duration::from_millis(ms), &opts)
        .expect("render_rgba_at should succeed");
    assert_eq!((w, h), (size, size));
    rgba
}

fn px_at(rgba: &[u8], size: u32, x: u32, y: u32) -> [u8; 4] {
    let i = ((y * size + x) * 4) as usize;
    [rgba[i], rgba[i + 1], rgba[i + 2], rgba[i + 3]]
}

#[test]
fn compiled_svg_is_send_sync_and_static_has_no_anim() {
    assert_send_sync::<CompiledSvg>();
    let doc = compile(
        r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10">
            <rect width="10" height="10" fill="#ff0000"/>
        </svg>"##,
    );
    assert!(!doc.is_animated());
    assert_eq!(doc.timeline(), SvgTimeline::default());
    let opts = RenderOptions {
        target_px: [10, 10],
        ..RenderOptions::default()
    };
    let base = doc.render_rgba(&opts).unwrap().2;
    let at_500 = doc.render_rgba_at(Duration::from_millis(500), &opts).unwrap().2;
    assert_eq!(base, at_500);
}

#[test]
fn smil_animate_opacity_fill_and_freeze_vs_remove() {
    let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10">
        <rect width="10" height="10" fill="#ff0000" opacity="1">
            <animate attributeName="fill" from="#ff0000" to="#0000ff" dur="1s" fill="freeze"/>
            <animate attributeName="opacity" from="0" to="1" begin="0.5s" dur="1s" fill="remove"/>
        </rect>
    </svg>"##;
    let doc = compile(svg);
    assert!(doc.is_animated());
    let tl = doc.timeline();
    assert_eq!(tl.track_count, 2);
    assert!(!tl.is_indefinite);
    assert_eq!(tl.finite_duration, Duration::from_millis(1500));
    assert_eq!(tl.cycle_duration, None);

    // t = 0: fill is red, opacity animation hasn't begun (base 1.0).
    let p0 = px_at(&render_px(&doc, 0, 10), 10, 5, 5);
    assert_eq!(p0, [255, 0, 0, 255]);

    // t = 500ms: fill is purple-ish, opacity animation starts at 0.
    let p500 = px_at(&render_px(&doc, 500, 10), 10, 5, 5);
    assert_eq!(p500[3], 0);

    // t = 1000ms: fill frozen at blue, opacity halfway (~128).
    let p1000 = px_at(&render_px(&doc, 1000, 10), 10, 5, 5);
    assert!(p1000[0] <= 2 && p1000[2] >= 250, "expected blue, got {p1000:?}");
    assert!((118..=138).contains(&p1000[3]), "expected ~128 alpha, got {p1000:?}");

    // t = 2000ms: fill stays frozen at blue, opacity removed back to base 1.0.
    let p2000 = px_at(&render_px(&doc, 2000, 10), 10, 5, 5);
    assert_eq!(p2000, [0, 0, 255, 255]);
}

#[test]
fn smil_animate_color_to_transparent_avoids_dark_fringe() {
    let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 8 8">
        <rect width="8" height="8" fill="#ffffff">
            <animate attributeName="fill" from="#ffffff" to="transparent" dur="1s" fill="freeze"/>
        </rect>
    </svg>"##;
    let doc = compile(svg);
    let mid = px_at(&render_px(&doc, 500, 8), 8, 4, 4);
    assert!(mid[0] >= 250 && mid[1] >= 250 && mid[2] >= 250, "expected white, got {mid:?}");
    assert!((120..=136).contains(&mid[3]), "expected ~128 alpha, got {mid:?}");
}

#[test]
fn smil_animate_geometry_href_and_by() {
    let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 20">
        <rect id="box" x="0" y="0" width="6" height="20" fill="#00ff00"/>
        <animate href="#box" attributeName="x" from="0" by="10" dur="1s" fill="freeze"/>
    </svg>"##;
    let doc = compile(svg);
    let f0 = render_px(&doc, 0, 20);
    assert_eq!(px_at(&f0, 20, 3, 10), [0, 255, 0, 255]);
    assert_eq!(px_at(&f0, 20, 13, 10)[3], 0);

    let f1 = render_px(&doc, 1000, 20);
    assert_eq!(px_at(&f1, 20, 3, 10)[3], 0);
    assert_eq!(px_at(&f1, 20, 13, 10), [0, 255, 0, 255]);
}

#[test]
fn smil_animate_path_morph_and_discrete_fallback() {
    let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 20">
        <path d="M 0 0 L 4 0 L 4 20 L 0 20 Z" fill="#ff0000">
            <animate attributeName="d"
                from="M 0 0 L 4 0 L 4 20 L 0 20 Z"
                to="M 0 0 L 20 0 L 20 20 L 0 20 Z"
                dur="1s" fill="freeze"/>
        </path>
    </svg>"##;
    let doc = compile(svg);
    let mid = render_px(&doc, 500, 20);
    // Halfway width is 12.
    assert_eq!(px_at(&mid, 20, 9, 10), [255, 0, 0, 255]);
    assert_eq!(px_at(&mid, 20, 16, 10)[3], 0);

    // Mismatched verb count falls back to discrete at 0.5.
    let mismatch = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 20">
        <path d="M 0 0 L 4 0 L 4 20 L 0 20 Z" fill="#00ff00">
            <animate attributeName="d"
                from="M 0 0 L 4 0 L 4 20 L 0 20 Z"
                to="M 0 0 L 20 0 L 20 10 L 20 20 L 0 20 Z"
                dur="1s" fill="freeze"/>
        </path>
    </svg>"##;
    let doc2 = compile(mismatch);
    assert_eq!(px_at(&render_px(&doc2, 400, 20), 20, 15, 10)[3], 0);
    assert_eq!(px_at(&render_px(&doc2, 600, 20), 20, 15, 10), [0, 255, 0, 255]);
}

#[test]
fn smil_calc_modes_spline_discrete_and_paced() {
    // Spline (0, 1, 0, 1) jumps rapidly toward 1 early in the segment.
    let spline = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 8 8">
        <rect width="8" height="8" fill="#ffffff">
            <animate attributeName="opacity" values="0;1" keyTimes="0;1"
                calcMode="spline" keySplines="0 1 0 1" dur="1s" fill="freeze"/>
        </rect>
    </svg>"##;
    let doc = compile(spline);
    let early = px_at(&render_px(&doc, 250, 8), 8, 4, 4)[3];
    assert!(early > 200, "expected fast ease-out alpha > 200, got {early}");

    // Discrete 3 values: [0, 0.333) -> red, [0.333, 0.667) -> green, [0.667, 1] -> blue.
    let disc = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 8 8">
        <rect width="8" height="8" fill="#000000">
            <animate attributeName="fill" values="#ff0000;#00ff00;#0000ff"
                calcMode="discrete" dur="3s" fill="freeze"/>
        </rect>
    </svg>"##;
    let doc_d = compile(disc);
    assert_eq!(px_at(&render_px(&doc_d, 500, 8), 8, 4, 4), [255, 0, 0, 255]);
    assert_eq!(px_at(&render_px(&doc_d, 1500, 8), 8, 4, 4), [0, 255, 0, 255]);
    assert_eq!(px_at(&render_px(&doc_d, 2500, 8), 8, 4, 4), [0, 0, 255, 255]);

    // Paced: 0 -> 2 -> 10 over 10s moves at constant 1 unit/s (at t=2s, x=2; at t=6s, x=6).
    let paced = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 10">
        <rect x="0" y="0" width="4" height="10" fill="#ff0000">
            <animate attributeName="x" values="0;2;10" calcMode="paced" dur="10s" fill="freeze"/>
        </rect>
    </svg>"##;
    let doc_p = compile(paced);
    let opts = RenderOptions { target_px: [20, 10], ..RenderOptions::default() };
    let f6 = doc_p.render_rgba_at(Duration::from_secs(6), &opts).unwrap().2;
    assert_eq!(px_at(&f6, 20, 8, 5), [255, 0, 0, 255]);
    assert_eq!(px_at(&f6, 20, 2, 5)[3], 0);
}

#[test]
fn smil_set_and_event_begin_ignored() {
    let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10">
        <rect width="10" height="10" fill="#ff0000">
            <set attributeName="fill" to="#00ff00" begin="1s" dur="1s"/>
            <set attributeName="fill" to="#0000ff" begin="click"/>
        </rect>
    </svg>"##;
    let doc = compile(svg);
    assert_eq!(doc.timeline().track_count, 1);
    assert_eq!(px_at(&render_px(&doc, 500, 10), 10, 5, 5), [255, 0, 0, 255]);
    assert_eq!(px_at(&render_px(&doc, 1500, 10), 10, 5, 5), [0, 255, 0, 255]);
    assert_eq!(px_at(&render_px(&doc, 2500, 10), 10, 5, 5), [255, 0, 0, 255]);
}

#[test]
fn smil_animate_transform_rotate_360_and_additive_sum() {
    // Bar in top half around (10, 10); rotating 90 deg moves it to right half, 180 to bottom.
    let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 20">
        <rect x="8" y="0" width="4" height="6" fill="#ff0000">
            <animateTransform attributeName="transform" type="rotate"
                from="0 10 10" to="360 10 10" dur="4s" repeatCount="indefinite"/>
        </rect>
    </svg>"##;
    let doc = compile(svg);
    assert!(doc.timeline().is_indefinite);
    assert_eq!(doc.timeline().cycle_duration, Some(Duration::from_secs(4)));

    let f0 = render_px(&doc, 0, 20);
    assert_eq!(px_at(&f0, 20, 10, 3), [255, 0, 0, 255]);
    let f90 = render_px(&doc, 1000, 20);
    assert_eq!(px_at(&f90, 20, 17, 10), [255, 0, 0, 255]);
    assert_eq!(px_at(&f90, 20, 10, 3)[3], 0);
    let f180 = render_px(&doc, 2000, 20);
    assert_eq!(px_at(&f180, 20, 10, 17), [255, 0, 0, 255]);

    // Additive sum composes on top of base transform.
    let add = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 20">
        <rect x="0" y="0" width="4" height="4" fill="#00ff00" transform="translate(5, 0)">
            <animateTransform attributeName="transform" type="translate"
                from="0 0" to="10 0" dur="1s" additive="sum" fill="freeze"/>
        </rect>
    </svg>"##;
    let doc_a = compile(add);
    let fa = render_px(&doc_a, 1000, 20);
    assert_eq!(px_at(&fa, 20, 17, 2), [0, 255, 0, 255]);
    assert_eq!(px_at(&fa, 20, 12, 2)[3], 0);
}

#[test]
fn smil_animate_motion_path_mpath_and_rotate_auto() {
    let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 20">
        <defs>
            <path id="track" d="M 10 2 L 10 18"/>
        </defs>
        <rect x="-4" y="-1" width="8" height="2" fill="#ff0000">
            <animateMotion dur="2s" rotate="auto" fill="freeze">
                <mpath href="#track"/>
            </animateMotion>
        </rect>
    </svg>"##;
    let doc = compile(svg);
    // At t=1s, center is (10, 10) and tangent is straight down (90 deg), so the 8x2 bar is vertical.
    let mid = render_px(&doc, 1000, 20);
    assert_eq!(px_at(&mid, 20, 10, 7), [255, 0, 0, 255]);
    assert_eq!(px_at(&mid, 20, 10, 13), [255, 0, 0, 255]);
    assert_eq!(px_at(&mid, 20, 14, 10)[3], 0);

    // keyPoints reverses motion along path.
    let rev = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 20">
        <rect x="-2" y="-2" width="4" height="4" fill="#0000ff">
            <animateMotion path="M 2 10 L 18 10" keyPoints="1;0" keyTimes="0;1"
                calcMode="linear" dur="1s" fill="freeze"/>
        </rect>
    </svg>"##;
    let doc_r = compile(rev);
    assert_eq!(px_at(&render_px(&doc_r, 0, 20), 20, 18, 10), [0, 0, 255, 255]);
    assert_eq!(px_at(&render_px(&doc_r, 1000, 20), 20, 2, 10), [0, 0, 255, 255]);
}

#[test]
fn css_keyframes_shorthand_longhands_transform_origin_and_direction() {
    let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 20">
        <style>
            @keyframes spin {
                from { transform: rotate(0deg); }
                to { transform: rotate(360deg); }
            }
            .blade {
                transform-origin: center;
                animation: spin 4s linear infinite;
            }
        </style>
        <rect class="blade" x="8" y="0" width="4" height="6" fill="#ff0000"/>
    </svg>"##;
    let doc = compile(svg);
    assert!(doc.is_animated());
    assert_eq!(px_at(&render_px(&doc, 1000, 20), 20, 17, 10), [255, 0, 0, 255]);
    assert_eq!(px_at(&render_px(&doc, 3000, 20), 20, 3, 10), [255, 0, 0, 255]);

    // Longhands + alternate + fill-mode: both + delay + omitted 0% keyframe + @-webkit-keyframes.
    let lh = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10">
        <style>
            @-webkit-keyframes pulse {
                to { opacity: 0; }
            }
            rect {
                opacity: 1;
                animation-name: pulse;
                animation-duration: 1s;
                animation-delay: 500ms;
                animation-timing-function: linear;
                animation-iteration-count: 2;
                animation-direction: alternate;
                animation-fill-mode: both;
            }
        </style>
        <rect width="10" height="10" fill="#00ff00"/>
    </svg>"##;
    let doc_l = compile(lh);
    assert_eq!(px_at(&render_px(&doc_l, 0, 10), 10, 5, 5)[3], 255);
    assert_eq!(px_at(&render_px(&doc_l, 1500, 10), 10, 5, 5)[3], 0);
    assert_eq!(px_at(&render_px(&doc_l, 2500, 10), 10, 5, 5)[3], 255);
}

#[test]
fn css_transform_box_fill_box_steps_and_paused() {
    let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 20">
        <style>
            @keyframes turn { from { transform: rotate(0deg); } to { transform: rotate(90deg); } }
            rect {
                transform-box: fill-box;
                transform-origin: center;
                animation: turn 1s linear forwards;
            }
        </style>
        <rect x="2" y="4" width="8" height="2" fill="#ff0000"/>
    </svg>"##;
    let doc = compile(svg);
    // Rect center is (6, 5); rotated 90 deg becomes 2x8 spanning x=[5,7], y=[1,9].
    let end = render_px(&doc, 1000, 20);
    let top = px_at(&end, 20, 6, 2);
    let bot = px_at(&end, 20, 6, 8);
    assert!(top[0] == 255 && top[1] == 0 && top[2] == 0 && top[3] >= 245, "got {top:?}");
    assert!(bot[0] == 255 && bot[1] == 0 && bot[2] == 0 && bot[3] >= 245, "got {bot:?}");
    assert_eq!(px_at(&end, 20, 3, 5)[3], 0);

    // Paused animation with negative delay stays frozen at its t=0 sampled frame.
    let paused = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 8 8">
        <style>
            @keyframes fade { from { opacity: 0; } to { opacity: 1; } }
            rect { animation: fade 2s linear -1s infinite paused; }
        </style>
        <rect width="8" height="8" fill="#ffffff"/>
    </svg>"##;
    let doc_p = compile(paused);
    let a0 = px_at(&render_px(&doc_p, 0, 8), 8, 4, 4)[3];
    let a1 = px_at(&render_px(&doc_p, 1500, 8), 8, 4, 4)[3];
    assert_eq!(a0, a1);
    assert!((120..=136).contains(&a0), "expected ~128 alpha, got {a0}");

    // steps(2, end): [0, 0.5) -> 0, [0.5, 1) -> 0.5, 1 -> 1.
    let steps = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 8 8">
        <style>
            @keyframes fade { from { opacity: 0; } to { opacity: 1; } }
            rect { animation: fade 1s steps(2, end) forwards; }
        </style>
        <rect width="8" height="8" fill="#ffffff"/>
    </svg>"##;
    let doc_s = compile(steps);
    assert_eq!(px_at(&render_px(&doc_s, 250, 8), 8, 4, 4)[3], 0);
    let mid = px_at(&render_px(&doc_s, 750, 8), 8, 4, 4)[3];
    assert!((120..=136).contains(&mid), "expected ~128 alpha, got {mid}");
    assert_eq!(px_at(&render_px(&doc_s, 1000, 8), 8, 4, 4)[3], 255);
}

#[test]
fn css_stroke_dashoffset_animation() {
    let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 10">
        <style>
            @keyframes dash { from { stroke-dashoffset: 0; } to { stroke-dashoffset: 10; } }
            line {
                stroke: #ff0000;
                stroke-width: 10;
                stroke-dasharray: 10 10;
                animation: dash 1s linear forwards;
            }
        </style>
        <line x1="0" y1="5" x2="20" y2="5"/>
    </svg>"##;
    let doc = compile(svg);
    let opts = RenderOptions { target_px: [20, 10], ..RenderOptions::default() };
    let f0 = doc.render_rgba_at(Duration::ZERO, &opts).unwrap().2;
    let f1 = doc.render_rgba_at(Duration::from_secs(1), &opts).unwrap().2;
    assert_eq!(px_at(&f0, 20, 5, 5), [255, 0, 0, 255]);
    assert_eq!(px_at(&f0, 20, 15, 5)[3], 0);
    assert_eq!(px_at(&f1, 20, 5, 5)[3], 0);
    assert_eq!(px_at(&f1, 20, 15, 5), [255, 0, 0, 255]);
}

#[test]
fn timeline_lcm_alternate_and_overflow() {
    let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10">
        <style>
            @keyframes a { from { opacity: 0; } to { opacity: 1; } }
            #r1 { animation: a 1s linear infinite alternate; }
            #r2 { animation: a 3s linear infinite; }
            #r3 { animation: a 5s linear 1 forwards; }
        </style>
        <rect id="r1" width="10" height="10"/>
        <rect id="r2" width="10" height="10"/>
        <rect id="r3" width="10" height="10"/>
    </svg>"##;
    let tl = compile(svg).timeline();
    assert!(tl.is_indefinite);
    // r1 alternates => 2s cycle; LCM(2s, 3s) = 6s.
    assert_eq!(tl.cycle_duration, Some(Duration::from_secs(6)));
    assert_eq!(tl.finite_duration, Duration::from_secs(5));
    assert_eq!(tl.suggested_duration(), Duration::from_secs(6));

    // Coprime large millisecond periods overflow MAX_TIMELINE_CYCLE_MS (600_000 ms).
    let big = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10">
        <rect width="10" height="10">
            <animate attributeName="opacity" from="0" to="1" dur="997ms" repeatCount="indefinite"/>
            <animate attributeName="fill-opacity" from="0" to="1" dur="991ms" repeatCount="indefinite"/>
        </rect>
    </svg>"##;
    let tl_big = compile(big).timeline();
    assert!(tl_big.is_indefinite);
    assert_eq!(tl_big.cycle_duration, None);
    assert_eq!(tl_big.max_period, Duration::from_millis(997));
    assert_eq!(tl_big.suggested_duration(), Duration::from_millis(997));
}

#[test]
fn reduced_motion_and_deterministic_random_access() {
    let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10">
        <rect width="10" height="10" fill="#ff0000">
            <animate attributeName="fill" from="#00ff00" to="#0000ff" dur="1s" repeatCount="indefinite"/>
        </rect>
    </svg>"##;
    let doc = compile(svg);
    let opts = RenderOptions { target_px: [10, 10], ..RenderOptions::default() };
    let base = doc.render_rgba(&opts).unwrap().2;
    let reduced = doc
        .render_rgba_at_with(
            Duration::from_millis(500),
            &opts,
            SampleOptions { reduced_motion: true },
        )
        .unwrap()
        .2;
    assert_eq!(base, reduced);

    let a = doc.render_rgba_at(Duration::from_millis(370), &opts).unwrap().2;
    let _ = doc.render_rgba_at(Duration::from_millis(9999), &opts).unwrap();
    let _ = doc.render_rgba_at(Duration::ZERO, &opts).unwrap();
    let b = doc.render_rgba_at(Duration::from_millis(370), &opts).unwrap().2;
    assert_eq!(a, b);

    let (w, h, _, pm) =
        render_compiled_svg_pixmap_at(&doc, Duration::from_millis(370), 10, &SvgOptions::default())
            .unwrap();
    assert_eq!((w, h), (10, 10));
    assert_eq!(pm.into_straight_rgba(), a);
}

#[test]
fn security_and_dos_bounds() {
    // Huge repeatCount and huge timestamp complete in O(1); <script>, onclick, external href ignored.
    let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10" onclick="evil()">
        <script>throw new Error("nope")</script>
        <rect id="r" width="10" height="10" fill="#ff0000">
            <animate attributeName="opacity" from="0" to="1" dur="1s" repeatCount="999999999999"/>
        </rect>
        <animate href="https://example.com/x.svg#r" attributeName="fill" to="#00ff00" dur="1s"/>
    </svg>"##;
    let doc = compile(svg);
    assert_eq!(doc.timeline().track_count, 1);
    let opts = RenderOptions { target_px: [10, 10], ..RenderOptions::default() };
    let far = doc.render_rgba_at(Duration::from_secs(1_000_000_000), &opts).unwrap().2;
    assert_eq!(px_at(&far, 10, 5, 5), [255, 0, 0, 255]);

    // Too many keyframes in one SMIL track -> Err.
    let mut vals = String::new();
    for i in 0..=MAX_ANIM_KEYFRAMES {
        if i > 0 { vals.push(';'); }
        vals.push('1');
    }
    let too_many_kf = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10"><rect width="10" height="10"><animate attributeName="opacity" values="{vals}" dur="1s"/></rect></svg>"#
    );
    assert!(CompiledSvg::parse(too_many_kf.as_bytes(), &SvgOptions::default()).is_err());

    // Too many tracks -> Err.
    let mut many_tracks = String::from(
        r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10"><rect width="10" height="10">"#,
    );
    for _ in 0..=MAX_ANIM_TRACKS {
        many_tracks.push_str(r#"<animate attributeName="opacity" from="0" to="1" dur="1s"/>"#);
    }
    many_tracks.push_str("</rect></svg>");
    assert!(CompiledSvg::parse(many_tracks.as_bytes(), &SvgOptions::default()).is_err());

    // Too many @keyframes rules -> Err.
    let mut many_kf_rules = String::from(
        r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10"><style>"#,
    );
    for i in 0..=MAX_CSS_KEYFRAMES_RULES {
        write!(many_kf_rules, "@keyframes k{i} {{ to {{ opacity: 0; }} }}").unwrap();
    }
    many_kf_rules.push_str("</style></svg>");
    assert!(CompiledSvg::parse(many_kf_rules.as_bytes(), &SvgOptions::default()).is_err());
}
