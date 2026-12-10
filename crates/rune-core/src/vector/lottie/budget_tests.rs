use crate::vector::{LottieAnimation, LottieError};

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
