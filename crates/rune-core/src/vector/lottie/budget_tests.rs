use crate::color::Color;
use crate::shape::{Area, FillRule, Op, Path};
use crate::vector::{
    LottieAnimation, LottieError, LottieLimits, Transform2D, VectorClip, VectorGeometry,
    VectorGroup, VectorNode, VectorScene, VectorShape,
};

#[test]
fn rejects_per_shape_paint_copy_and_gradient_stop_amplification() {
    // 1. Many trivial geometries painted by one animated multi-stop gradient fill must be charged
    //    per copy and rejected before allocating gigabytes of deep-cloned stops.
    let stop_vals: Vec<String> = (0..32)
        .flat_map(|i| {
            let t = i as f32 / 31.0;
            [format!("{t:.3}"), "1".into(), "0".into(), "0".into()]
        })
        .collect();
    let stop_str = stop_vals.join(",");
    let grad_kfs: Vec<String> = (0..300)
        .map(|i| format!(r#"{{"t":{i},"s":[{stop_str}]}}"#))
        .collect();
    let mut items: Vec<String> = (0..200)
        .map(|_| r#"{"ty":"rc","p":{"a":0,"k":[0,0]},"s":{"a":0,"k":[4,4]},"r":{"a":0,"k":0}}"#.to_owned())
        .collect();
    items.push(format!(
        r#"{{"ty":"gf","t":1,"s":{{"a":0,"k":[0,0]}},"e":{{"a":0,"k":[10,0]}},"g":{{"p":32,"k":{{"a":1,"k":[{}]}}}},"o":{{"a":0,"k":100}}}}"#,
        grad_kfs.join(","),
    ));
    let grad_bomb = format!(
        r#"{{"w":100,"h":100,"fr":30,"ip":0,"op":300,"layers":[{{"ind":1,"ty":4,"ip":0,"op":300,"shapes":[{}]}}]}}"#,
        items.join(","),
    );
    assert!(matches!(
        LottieAnimation::from_json_str(&grad_bomb),
        Err(LottieError::KeyframeLimitExceeded { .. })
    ));

    // 2. Many trivial geometries painted by one heavily animated solid fill must also charge each copy.
    let color_kfs: Vec<String> = (0..1000)
        .map(|i| format!(r#"{{"t":{i},"s":[1,0,0,1]}}"#))
        .collect();
    let mut solid_items: Vec<String> = (0..100)
        .map(|_| r#"{"ty":"rc","p":{"a":0,"k":[0,0]},"s":{"a":0,"k":[4,4]},"r":{"a":0,"k":0}}"#.to_owned())
        .collect();
    solid_items.push(format!(
        r#"{{"ty":"fl","c":{{"a":1,"k":[{}]}},"o":{{"a":0,"k":100}}}}"#,
        color_kfs.join(","),
    ));
    let solid_bomb = format!(
        r#"{{"w":100,"h":100,"fr":30,"ip":0,"op":1000,"layers":[{{"ind":1,"ty":4,"ip":0,"op":1000,"shapes":[{}]}}]}}"#,
        solid_items.join(","),
    );
    assert!(matches!(
        LottieAnimation::from_json_str(&solid_bomb),
        Err(LottieError::KeyframeLimitExceeded { .. })
    ));

    // 3. Within-budget copied gradient fills are accurately reflected in estimated_bytes().
    let small_kfs: Vec<String> = (0..10)
        .map(|i| format!(r#"{{"t":{i},"s":[{stop_str}]}}"#))
        .collect();
    let mut small_items: Vec<String> = (0..20)
        .map(|_| r#"{"ty":"rc","p":{"a":0,"k":[0,0]},"s":{"a":0,"k":[4,4]},"r":{"a":0,"k":0}}"#.to_owned())
        .collect();
    small_items.push(format!(
        r#"{{"ty":"gf","t":1,"s":{{"a":0,"k":[0,0]}},"e":{{"a":0,"k":[10,0]}},"g":{{"p":32,"k":{{"a":1,"k":[{}]}}}},"o":{{"a":0,"k":100}}}}"#,
        small_kfs.join(","),
    ));
    let small_grad = format!(
        r#"{{"w":100,"h":100,"fr":30,"ip":0,"op":10,"layers":[{{"ind":1,"ty":4,"ip":0,"op":10,"shapes":[{}]}}]}}"#,
        small_items.join(","),
    );
    let anim = LottieAnimation::from_json_str(&small_grad).expect("bounded gradient copies parse");
    let min_stop_bytes = 20 * 10 * 32 * std::mem::size_of::<(f32, crate::color::Color)>();
    assert!(
        anim.estimated_bytes() >= min_stop_bytes,
        "estimated_bytes ({}) must account for copied gradient stops (>= {min_stop_bytes})",
        anim.estimated_bytes()
    );
}

#[test]
fn rejects_hidden_precomp_non_object_dag_and_matte_walk_dos() {
    // 1. Precomp packed with hidden layers referenced many times fails immediately on layer cap.
    let hidden_layers: Vec<&str> = std::iter::repeat_n(r#"{"hd":true}"#, 2_500).collect();
    let refs: Vec<String> = (1..=32)
        .map(|ind| format!(r#"{{"ind":{ind},"ty":0,"refId":"h","st":0,"ip":0,"op":30}}"#))
        .collect();
    let hidden_bomb = format!(
        r#"{{"w":100,"h":100,"fr":30,"ip":0,"op":30,"assets":[{{"id":"h","layers":[{}]}}],"layers":[{}]}}"#,
        hidden_layers.join(","),
        refs.join(","),
    );
    assert!(matches!(
        LottieAnimation::from_json_str(&hidden_bomb),
        Err(LottieError::LayerLimitExceeded { .. })
    ));

    // 2. Precomp packed with non-object layer entries also fails immediately on layer cap.
    let nulls: Vec<&str> = std::iter::repeat_n("null", 2_500).collect();
    let null_bomb = format!(
        r#"{{"w":100,"h":100,"fr":30,"ip":0,"op":30,"assets":[{{"id":"h","layers":[{}]}}],"layers":[{}]}}"#,
        nulls.join(","),
        refs.join(","),
    );
    assert!(matches!(
        LottieAnimation::from_json_str(&null_bomb),
        Err(LottieError::LayerLimitExceeded { .. })
    ));

    // 3. Exponential precomp DAG (2^14 leaf visits within max_precomp_depth = 16) fails fast.
    let mut dag_assets = Vec::new();
    for level in 0..14usize {
        let next = format!("p{}", level + 1);
        dag_assets.push(format!(
            r#"{{"id":"p{level}","layers":[{{"ind":1,"ty":0,"refId":"{next}","st":0,"ip":0,"op":30}},{{"ind":2,"ty":0,"refId":"{next}","st":0,"ip":0,"op":30}}]}}"#,
        ));
    }
    dag_assets.push(r#"{"id":"p14","layers":[{"hd":true}]}"#.to_owned());
    let dag_bomb = format!(
        r#"{{"w":100,"h":100,"fr":30,"ip":0,"op":30,"assets":[{}],"layers":[{{"ind":1,"ty":0,"refId":"p0","st":0,"ip":0,"op":30}}]}}"#,
        dag_assets.join(","),
    );
    assert!(matches!(
        LottieAnimation::from_json_str(&dag_bomb),
        Err(LottieError::LayerLimitExceeded { .. })
    ));

    // 4. Matte source with massive empty-group list exceeds the lowering walk budget immediately.
    let empty_groups: Vec<&str> = std::iter::repeat_n(r#"{"ty":"gr","it":[]}"#, 70_000).collect();
    let matte_walk_bomb = format!(
        r##"{{"w":100,"h":100,"fr":30,"ip":0,"op":30,"layers":[{{"ind":1,"ty":4,"td":1,"ip":0,"op":30,"shapes":[{}]}},{{"ind":2,"ty":1,"sw":10,"sh":10,"sc":"#ffffff","tt":1,"tp":1,"ip":0,"op":30}}]}}"##,
        empty_groups.join(","),
    );
    assert!(matches!(
        LottieAnimation::from_json_str(&matte_walk_bomb),
        Err(LottieError::ShapeLimitExceeded { .. })
    ));

    // 5. Matte source with 200 empty groups reused by 500 matte consumers extracts ONCE via cache.
    let small_empty_groups: Vec<&str> = std::iter::repeat_n(r#"{"ty":"gr","it":[]}"#, 200).collect();
    let mut matte_layers = vec![format!(
        r#"{{"ind":1,"ty":4,"td":1,"ip":0,"op":30,"shapes":[{}]}}"#,
        small_empty_groups.join(","),
    )];
    for ind in 2..=501 {
        matte_layers.push(format!(
            r##"{{"ind":{ind},"ty":1,"sw":10,"sh":10,"sc":"#ffffff","tt":1,"tp":1,"ip":0,"op":30}}"##
        ));
    }
    let reused_matte = format!(
        r#"{{"w":100,"h":100,"fr":30,"ip":0,"op":30,"layers":[{}]}}"#,
        matte_layers.join(","),
    );
    assert!(
        LottieAnimation::from_json_str(&reused_matte).is_ok(),
        "cached matte source extraction must handle 500 consumers without re-walking"
    );
}

fn collect_shapes<'a>(nodes: &'a [VectorNode], out: &mut Vec<&'a VectorShape>) {
    for node in nodes {
        match node {
            VectorNode::Group(g) => collect_shapes(&g.children, out),
            VectorNode::Shape(s) => out.push(s),
        }
    }
}

fn first_area(anim: &LottieAnimation) -> &Area {
    let mut shapes = Vec::new();
    collect_shapes(anim.scene().nodes(), &mut shapes);
    shapes
        .into_iter()
        .find_map(|s| match &s.geometry {
            VectorGeometry::Area(a) => Some(a),
            _ => None,
        })
        .expect("expected at least one VectorGeometry::Area")
}

#[test]
fn caches_static_lottie_geometry_and_preserves_sdf_and_animated_paths() {
    let rotating = r#"{
      "w": 120, "h": 120, "fr": 60, "ip": 0, "op": 60,
      "layers": [{
        "ind": 1, "ty": 4, "ip": 0, "op": 60,
        "shapes": [{
          "ty": "gr",
          "it": [
            { "ty": "rc", "p": { "a": 0, "k": [0, 0] }, "s": { "a": 0, "k": [30, 20] }, "r": { "a": 0, "k": 0 } },
            { "ty": "el", "p": { "a": 0, "k": [20, 0] }, "s": { "a": 0, "k": [24, 16] } },
            { "ty": "fl", "c": { "a": 0, "k": [1, 0, 0, 1] }, "o": { "a": 0, "k": 100 } },
            { "ty": "rd", "r": { "a": 0, "k": 6 } },
            { "ty": "tr", "p": { "a": 0, "k": [50, 50] }, "a": { "a": 0, "k": [0, 0] }, "s": { "a": 0, "k": [100, 100] }, "r": { "a": 1, "k": [{ "t": 0, "s": [0] }, { "t": 60, "s": [180] }] }, "o": { "a": 0, "k": 100 } }
          ]
        }]
      }]
    }"#;
    let anim = LottieAnimation::from_json_str(rotating).expect("valid rotating group");
    let s0 = anim.sample_shape(0.0);
    let [Op::FillArea { area: e0, .. }, Op::Rect { radius, .. }] = s0.ops.as_slice() else {
        panic!("expected FillArea ellipse then SDF Op::Rect at t=0, got {:?}", s0.ops);
    };
    assert!((*radius - 6.0).abs() <= 1e-4, "expected rd radius 6, got {radius}");
    assert!(e0.rounded_rect().is_none());

    let s1 = anim.sample_shape(0.25);
    let [Op::FillArea { area: e1, .. }, Op::FillArea { area: r1, .. }] = s1.ops.as_slice() else {
        panic!("expected two FillArea ops at t=0.25, got {:?}", s1.ops);
    };
    let s2 = anim.sample_shape(0.5);
    let [Op::FillArea { area: e2, .. }, Op::FillArea { area: r2, .. }] = s2.ops.as_slice() else {
        panic!("expected two FillArea ops at t=0.5, got {:?}", s2.ops);
    };
    assert_eq!(e0.triangles().1.as_ptr(), e1.triangles().1.as_ptr());
    assert_eq!(e1.triangles().1.as_ptr(), e2.triangles().1.as_ptr());
    assert_eq!(r1.triangles().1.as_ptr(), r2.triangles().1.as_ptr());
    assert!(!e1.shares(e2) && !r1.shares(r2));
    assert!(r1.rounded_rect().is_none());

    // Non-uniform rounded-rect Area keeps Op::RectCorners SDF fast path without squaring opacity.
    let corners = Area::from_rounded_rect([0.0, 0.0, 20.0, 10.0], [2.0, 4.0, 0.0, 6.0], FillRule::NonZero);
    let corners_shape = VectorScene::new(40.0, 40.0)
        .shape(VectorShape::area(corners).fill_color(Color::WHITE).opacity(0.5))
        .sample_shape(0.0);
    let [Op::RectCorners(rc)] = corners_shape.ops.as_slice() else {
        panic!("expected Op::RectCorners, got {:?}", corners_shape.ops);
    };
    assert_eq!(rc.radii, [2.0, 4.0, 0.0, 6.0]);
    assert!((rc.color.a - 0.5).abs() <= 1e-4, "opacity must not be squared, got {}", rc.color.a);

    // Offset static ellipse keeps identity local transform (group-local gradients), shares Arc
    // across duplicate fills with the same rule, and uses Path for its stroke.
    let multi = r#"{
      "w": 120, "h": 120, "fr": 60, "ip": 0, "op": 60,
      "layers": [{
        "ind": 1, "ty": 4, "ip": 0, "op": 60,
        "shapes": [{
          "ty": "gr",
          "it": [
            { "ty": "el", "p": { "a": 0, "k": [25, 15] }, "s": { "a": 0, "k": [40, 24] } },
            { "ty": "fl", "c": { "a": 0, "k": [1, 0, 0, 1] }, "o": { "a": 0, "k": 100 } },
            { "ty": "gf", "t": 1, "s": { "a": 0, "k": [0, 0] }, "e": { "a": 0, "k": [40, 0] }, "g": { "p": 2, "k": { "a": 0, "k": [0, 1, 0, 0, 1, 0, 0, 1] } }, "o": { "a": 0, "k": 100 } },
            { "ty": "st", "c": { "a": 0, "k": [1, 1, 1, 1] }, "o": { "a": 0, "k": 100 }, "w": { "a": 0, "k": 2 } },
            { "ty": "tr", "p": { "a": 0, "k": [0, 0] }, "a": { "a": 0, "k": [0, 0] }, "s": { "a": 0, "k": [100, 100] }, "r": { "a": 1, "k": [{ "t": 0, "s": [0] }, { "t": 60, "s": [90] }] }, "o": { "a": 0, "k": 100 } }
          ]
        }]
      }]
    }"#;
    let multi_anim = LottieAnimation::from_json_str(multi).expect("valid multi-painted ellipse");
    let mut shapes = Vec::new();
    collect_shapes(multi_anim.scene().nodes(), &mut shapes);
    let mut fill_areas = Vec::new();
    let mut stroke_paths = 0usize;
    for s in shapes {
        assert_eq!(s.transform.as_constant(), Some(&Transform2D::IDENTITY));
        if s.fill.is_some() {
            let VectorGeometry::Area(a) = &s.geometry else { panic!("expected Area for fill") };
            fill_areas.push(a);
        } else {
            assert!(matches!(s.geometry, VectorGeometry::Path(_)));
            stroke_paths += 1;
        }
    }
    assert_eq!(fill_areas.len(), 2);
    assert_eq!(stroke_paths, 1);
    assert!(fill_areas[0].shares(fill_areas[1]));
    let grad_ptr = |t: f64| {
        multi_anim
            .sample_shape(t)
            .ops
            .into_iter()
            .find_map(|op| match op {
                Op::FillAreaGradient { area, .. } => Some(area.triangles().1.as_ptr()),
                _ => None,
            })
            .expect("expected FillAreaGradient")
    };
    assert_eq!(grad_ptr(0.25), grad_ptr(0.5));

    // Animated ellipse, animated rect, and static rect with animated `rd` stay parametric.
    let animated = r#"{
      "w": 100, "h": 100, "fr": 30, "ip": 0, "op": 30,
      "layers": [{
        "ind": 1, "ty": 4, "ip": 0, "op": 30,
        "shapes": [
          { "ty": "gr", "it": [
            { "ty": "el", "p": { "a": 0, "k": [0, 0] }, "s": { "a": 1, "k": [{ "t": 0, "s": [10, 10] }, { "t": 30, "s": [30, 30] }] } },
            { "ty": "fl", "c": { "a": 0, "k": [1, 0, 0, 1] }, "o": { "a": 0, "k": 100 } }
          ]},
          { "ty": "gr", "it": [
            { "ty": "rc", "p": { "a": 0, "k": [0, 0] }, "s": { "a": 1, "k": [{ "t": 0, "s": [10, 10] }, { "t": 30, "s": [30, 30] }] }, "r": { "a": 0, "k": 0 } },
            { "ty": "fl", "c": { "a": 0, "k": [0, 1, 0, 1] }, "o": { "a": 0, "k": 100 } }
          ]},
          { "ty": "gr", "it": [
            { "ty": "rc", "p": { "a": 0, "k": [0, 0] }, "s": { "a": 0, "k": [20, 20] }, "r": { "a": 0, "k": 0 } },
            { "ty": "fl", "c": { "a": 0, "k": [0, 0, 1, 1] }, "o": { "a": 0, "k": 100 } },
            { "ty": "rd", "r": { "a": 1, "k": [{ "t": 0, "s": [0] }, { "t": 30, "s": [8] }] } }
          ]}
        ]
      }]
    }"#;
    let anim_dyn = LottieAnimation::from_json_str(animated).expect("valid animated shapes");
    let mut dyn_shapes = Vec::new();
    collect_shapes(anim_dyn.scene().nodes(), &mut dyn_shapes);
    let ellipses = dyn_shapes.iter().filter(|s| matches!(s.geometry, VectorGeometry::Ellipse { .. })).count();
    let rects = dyn_shapes.iter().filter(|s| matches!(s.geometry, VectorGeometry::Rect { .. })).count();
    assert_eq!((ellipses, rects), (1, 2));
}

#[test]
fn clipped_even_odd_area_and_reflected_area_preserve_rule_and_winding() {
    let ring = Path::new()
        .polygon([[10.0, 10.0], [90.0, 10.0], [90.0, 90.0], [10.0, 90.0]])
        .polygon([[30.0, 30.0], [70.0, 30.0], [70.0, 70.0], [30.0, 70.0]]);
    let eo = Area::new(&ring, FillRule::EvenOdd);
    let clip = Path::new().polygon([[0.0, 0.0], [100.0, 0.0], [100.0, 100.0], [0.0, 100.0]]);
    let clipped = VectorScene::new(100.0, 100.0)
        .group(
            VectorGroup::new()
                .clip(VectorClip::new(clip))
                .shape(VectorShape::area(eo.clone()).fill_color(Color::WHITE)),
        )
        .sample_shape(0.0);
    assert!(
        matches!(clipped.ops.as_slice(), [Op::FillCompound { rule: FillRule::EvenOdd, .. }]),
        "clipped EvenOdd Area must preserve fill rule, got {:?}",
        clipped.ops
    );

    let reflected = VectorScene::new(100.0, 100.0)
        .group(
            VectorGroup::new()
                .transform(Transform2D::new().scaled_xy([-1.0, 1.0]).translated([100.0, 0.0]))
                .shape(VectorShape::area(eo.clone()).fill_color(Color::WHITE)),
        )
        .sample_shape(0.0);
    let [Op::FillArea { area: flipped, .. }] = reflected.ops.as_slice() else {
        panic!("expected Op::FillArea for reflected Area, got {:?}", reflected.ops);
    };
    let (base_tris, flip_tris) = (eo.triangles().1, flipped.triangles().1);
    assert_ne!(flip_tris.as_ptr(), base_tris.as_ptr());
    assert_eq!(flip_tris.len(), base_tris.len());
    for (&([a, b, c], aa), &(idx_f, aa_f)) in base_tris.iter().zip(flip_tris) {
        assert_eq!(idx_f, [a, c, b]);
        assert_eq!(aa_f, (aa & 0b010) | ((aa & 0b001) << 2) | ((aa & 0b100) >> 2));
    }
}

#[test]
fn static_ellipse_and_repeater_enforce_vertex_budget_and_dedup_estimated_bytes() {
    let el = r#"{"ty":"el","p":{"a":0,"k":[0,0]},"s":{"a":0,"k":[400,400]}}"#;
    let fl = r#"{"ty":"fl","c":{"a":0,"k":[1,0,0,1]},"o":{"a":0,"k":100}}"#;
    let rp = r#"{"ty":"rp","c":{"a":0,"k":64},"o":{"a":0,"k":0},"tr":{"p":{"a":0,"k":[1,0]},"a":{"a":0,"k":[0,0]},"s":{"a":0,"k":[100,100]},"r":{"a":0,"k":0},"so":{"a":0,"k":100},"eo":{"a":0,"k":100}}}"#;
    let wrap = |it: &str| {
        format!(
            r#"{{"w":500,"h":500,"fr":30,"ip":0,"op":30,"layers":[{{"ind":1,"ty":4,"ip":0,"op":30,"shapes":[{{"ty":"gr","it":[{it}]}}]}}]}}"#
        )
    };

    let one_json = wrap(&format!("{el},{fl}"));
    let one = LottieAnimation::from_json_str(&one_json).expect("single static ellipse parses");
    let area = first_area(&one);
    let single_verts = area.vertex_count();
    let area_bytes = area.retained_bytes();
    assert!(single_verts > 16 && area_bytes > 0);

    let tight_single = LottieLimits { max_total_vertices: single_verts - 1, ..LottieLimits::default() };
    assert!(matches!(
        LottieAnimation::from_json_str_with_limits(&one_json, &tight_single),
        Err(LottieError::VertexLimitExceeded { max }) if max == single_verts - 1
    ));

    let dup_paint_json = wrap(&format!("{el},{fl},{fl}"));
    let tight_dup = LottieLimits { max_total_vertices: single_verts, ..LottieLimits::default() };
    assert!(matches!(
        LottieAnimation::from_json_str_with_limits(&dup_paint_json, &tight_dup),
        Err(LottieError::VertexLimitExceeded { max }) if max == single_verts
    ));

    let repeated_json = wrap(&format!("{el},{fl},{rp}"));
    let tight_rep = LottieLimits { max_total_vertices: single_verts * 10, ..LottieLimits::default() };
    assert!(matches!(
        LottieAnimation::from_json_str_with_limits(&repeated_json, &tight_rep),
        Err(LottieError::VertexLimitExceeded { max }) if max == single_verts * 10
    ));

    let repeated = LottieAnimation::from_json_str(&repeated_json).expect("64x repeater parses");
    let many_els: Vec<&str> = std::iter::repeat_n(el, 64).collect();
    let many_json = wrap(&format!("{},{fl}", many_els.join(",")));
    let many_distinct = LottieAnimation::from_json_str(&many_json).expect("64 distinct ellipses parse");

    assert!(one.estimated_bytes() >= area_bytes);
    assert!(many_distinct.estimated_bytes() >= one.estimated_bytes() + 63 * area_bytes);
    assert_eq!(
        repeated.estimated_bytes(),
        one.estimated_bytes() + 127 * std::mem::size_of::<VectorNode>()
    );
    assert!(repeated.estimated_bytes() < many_distinct.estimated_bytes());
}

#[test]
fn polystar_caching_ellipse_direction_parity_and_bowtie_vertex_budget() {
    let wrap = |it: &str| {
        format!(
            r#"{{"w":120,"h":120,"fr":30,"ip":0,"op":30,"layers":[{{"ind":1,"ty":4,"ip":0,"op":30,"shapes":[{{"ty":"gr","it":[{it}]}}]}}]}}"#
        )
    };
    let fl = r#"{"ty":"fl","c":{"a":0,"k":[1,0,0,1]},"o":{"a":0,"k":100}}"#;
    let first_fill_area = |anim: &LottieAnimation, t: f64| {
        let shape = anim.sample_shape(t);
        let [Op::FillArea { area, .. }] = shape.ops.as_slice() else {
            panic!("expected single FillArea at t={t}, got {:?}", shape.ops);
        };
        area.clone()
    };

    // 1. Polystars always sample `pt`/`or`/`ir` at `t = 0.0` (matching pre-existing lowering, as
    // `VectorGeometry` has no animated polystar variant) and cache fills to `Area`, while animated
    // `r` and `p` remain animated via `VectorShape.transform` and reuse `Arc<[Triangle]>`.
    let static_sr = wrap(&format!(
        r#"{{"ty":"sr","sy":1,"pt":{{"a":0,"k":5}},"p":{{"a":0,"k":[0,0]}},"r":{{"a":0,"k":0}},"or":{{"a":0,"k":20}},"ir":{{"a":0,"k":10}},"os":{{"a":0,"k":0}},"is":{{"a":0,"k":0}}}},{fl}"#
    ));
    let static_anim = LottieAnimation::from_json_str(&static_sr).expect("static polystar parses");
    let static_area = first_fill_area(&static_anim, 0.0);
    let mut shapes = Vec::new();
    collect_shapes(static_anim.scene().nodes(), &mut shapes);
    assert!(matches!(shapes.as_slice(), [s] if matches!(s.geometry, VectorGeometry::Area(_))));

    let rotating_sr = wrap(&format!(
        r#"{{"ty":"sr","sy":1,"pt":{{"a":0,"k":5}},"p":{{"a":0,"k":[10,20]}},"r":{{"a":1,"k":[{{"t":0,"s":[0]}},{{"t":30,"s":[90]}}]}},"or":{{"a":0,"k":20}},"ir":{{"a":0,"k":10}}}},{fl}"#
    ));
    let rot_anim = LottieAnimation::from_json_str(&rotating_sr).expect("rotating polystar parses");
    let mut rot_shapes = Vec::new();
    collect_shapes(rot_anim.scene().nodes(), &mut rot_shapes);
    assert!(matches!(
        rot_shapes.as_slice(),
        [s] if matches!(s.geometry, VectorGeometry::Area(_)) && s.transform.as_constant().is_none()
    ));
    let r0 = first_fill_area(&rot_anim, 0.0);
    let r1 = first_fill_area(&rot_anim, 0.5);
    assert_eq!(r0.triangles().1.as_ptr(), r1.triangles().1.as_ptr());
    assert!(!r0.shares(&r1));
    assert_ne!(r0.triangles().0, r1.triangles().0);

    let anim_geom_sr = wrap(&format!(
        r#"{{"ty":"sr","sy":1,"pt":{{"a":1,"k":[{{"t":0,"s":[5]}},{{"t":30,"s":[8]}}]}},"p":{{"a":0,"k":[0,0]}},"r":{{"a":0,"k":0}},"or":{{"a":1,"k":[{{"t":0,"s":[20]}},{{"t":30,"s":[40]}}]}},"ir":{{"a":1,"k":[{{"t":0,"s":[10]}},{{"t":30,"s":[15]}}]}},"os":{{"a":1,"k":[{{"t":0,"s":[0]}},{{"t":30,"s":[50]}}]}},"is":{{"a":1,"k":[{{"t":0,"s":[0]}},{{"t":30,"s":[50]}}]}}}},{fl}"#
    ));
    let anim_geom = LottieAnimation::from_json_str(&anim_geom_sr).expect("keyed polystar parses");
    let mut ag_shapes = Vec::new();
    collect_shapes(anim_geom.scene().nodes(), &mut ag_shapes);
    assert!(matches!(ag_shapes.as_slice(), [s] if matches!(s.geometry, VectorGeometry::Area(_))));
    assert_eq!(first_fill_area(&anim_geom, 0.0).triangles().0, static_area.triangles().0);
    assert_eq!(first_fill_area(&anim_geom, 0.5).triangles().0, static_area.triangles().0);

    // 2. Static ellipses ignore `d: 3` just like animated ellipses (preserving trim winding).
    let stroke_pts = |dir: i32, size_prop: &str| -> Vec<[f32; 2]> {
        let json = wrap(&format!(
            r#"{{"ty":"el","d":{dir},"p":{{"a":0,"k":[50,50]}},"s":{size_prop}}},{{"ty":"st","c":{{"a":0,"k":[1,1,1,1]}},"o":{{"a":0,"k":100}},"w":{{"a":0,"k":2}}}},{{"ty":"tm","s":{{"a":0,"k":0}},"e":{{"a":0,"k":25}},"o":{{"a":0,"k":0}}}}"#
        ));
        let sampled = LottieAnimation::from_json_str(&json)
            .expect("trimmed ellipse parses")
            .sample_shape(0.0);
        let pts: Vec<[f32; 2]> = sampled
            .ops
            .into_iter()
            .flat_map(|op| match op {
                Op::Stroke { points, .. } => points,
                Op::StrokeStyled(s) => s.points,
                _ => Vec::new(),
            })
            .collect();
        assert!(pts.len() >= 2, "expected trimmed ellipse stroke for d={dir}");
        pts
    };
    let static_size = r#"{"a":0,"k":[40,40]}"#;
    let anim_size = r#"{"a":1,"k":[{"t":0,"s":[40,40]},{"t":30,"s":[60,60]}]}"#;
    let d1_pts = stroke_pts(1, static_size);
    let d3_pts = stroke_pts(3, static_size);
    let anim_d3_pts = stroke_pts(3, anim_size);
    assert_eq!(d1_pts, d3_pts);
    assert_eq!(d3_pts, anim_d3_pts);
    let min_x = d3_pts.iter().map(|p| p[0]).fold(f32::INFINITY, f32::min);
    let max_x = d3_pts.iter().map(|p| p[0]).fold(f32::NEG_INFINITY, f32::max);
    assert!(min_x >= 49.5 && max_x > 65.0, "expected CW trim on right, got ({min_x}, {max_x})");

    // 3. Self-intersecting 4-vertex bowtie charges its extra 5th mesh vertex against the budget.
    let limit_4 = LottieLimits { max_total_vertices: 4, ..LottieLimits::default() };
    let limit_5 = LottieLimits { max_total_vertices: 5, ..LottieLimits::default() };
    let open_quad = wrap(&format!(
        r#"{{"ty":"sh","ks":{{"a":0,"k":{{"c":false,"v":[[0,0],[10,0],[10,10],[0,10]],"i":[],"o":[]}}}}}},{fl}"#
    ));
    assert!(LottieAnimation::from_json_str_with_limits(&open_quad, &limit_4).is_ok());

    for closed in [false, true] {
        let bowtie = wrap(&format!(
            r#"{{"ty":"sh","ks":{{"a":0,"k":{{"c":{closed},"v":[[0,0],[10,10],[10,0],[0,10]],"i":[],"o":[]}}}}}},{fl}"#
        ));
        let parsed = LottieAnimation::from_json_str_with_limits(&bowtie, &limit_5)
            .expect("bowtie fits in 5-vertex budget");
        let area = first_area(&parsed);
        assert_eq!(area.triangles().0.len(), 5);
        assert_eq!(area.vertex_count(), 5);
        assert!(matches!(
            LottieAnimation::from_json_str_with_limits(&bowtie, &limit_4),
            Err(LottieError::VertexLimitExceeded { max: 4 })
        ));
    }
}
