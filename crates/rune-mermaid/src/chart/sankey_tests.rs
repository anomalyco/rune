use super::*;
use crate::MAX_ITEMS;

fn sankey(src: &str) -> Sankey {
    match crate::parse(src).map(|p| p.diagram) {
        Some(crate::Diagram::Sankey(s)) => s,
        _ => panic!("not a sankey diagram: {src:?}"),
    }
}

#[test]
fn rows_read_as_csv() {
    let s = sankey(
        "sankey-beta\n\nAgricultural 'waste',Bio-conversion,124.729\n\"Bio, conversion\",Liquid,0.597\n\"Say \"\"hi\"\"\",Losses,26.862\nbad row\nA,A,3\nA,B,-1\nA,B,x",
    );
    assert_eq!(s.nodes, ["Agricultural 'waste'", "Bio-conversion", "Bio, conversion", "Liquid", "Say \"hi\"", "Losses"]);
    assert_eq!(s.links.len(), 3, "self links, negative and unreadable values are skipped");
    assert_eq!(s.links[2], (4, 5, 26.862));
    assert!(crate::parse("sankey-beta\nnot,a number,here").is_none());
    let budget = format!("sankey-beta\n{}", (0..MAX_ITEMS).map(|i| format!("a{i},b{i},1")).collect::<Vec<_>>().join("\n"));
    assert!(crate::parse(&budget).is_none());
}

#[test]
fn sinks_go_last_and_cycles_stay_bounded() {
    let s = sankey("sankey-beta\nA,B,5\nB,C,3\nA,D,2\nC,B,1");
    let col = columns(&s);
    assert_eq!(col[0], 0);
    assert_eq!(col[3], *col.iter().max().unwrap(), "a sink sits in the last column");
    assert!(col.iter().all(|&c| c < s.nodes.len()));
}

#[test]
fn flows_run_left_to_right() {
    let paint = DiagramStyle::neutral(true);
    let s = crate::scene("sankey-beta\nSolar,Grid,10\nWind,Grid,20\nGrid,Homes,30", &paint, None).unwrap();
    let at = |t: &str| s.labels.iter().find(|l| l.text.starts_with(t)).unwrap().at;
    assert!(at("Solar")[0] < at("Grid")[0] && at("Grid")[0] < at("Homes")[0]);
    assert!(s.labels.iter().any(|l| l.text == "Grid 30"), "a node shows its flow");
}

#[test]
fn scales_tall_columns_and_large_flows_without_overflow() {
    let paint = DiagramStyle::neutral(true);
    let tall_src = format!(
        "sankey-beta\n{}",
        (0..28).map(|i| format!("Src,T{i},1")).collect::<Vec<_>>().join("\n"),
    );
    let tall = crate::scene(&tall_src, &paint, None).unwrap();
    assert!(tall.size.iter().all(|v| v.is_finite() && *v > 0.0));
    assert!(tall.size[1] > 450.0, "tall column height={}", tall.size[1]);

    let inf = DiagramStyle { max_width: f32::INFINITY, ..paint };
    let huge = crate::scene("sankey-beta\nA,C,2e38\nB,C,2e38\nC,D,2e38\nC,E,2e38", &inf, None).unwrap();
    assert!(huge.size.iter().all(|v| v.is_finite() && *v > 0.0));
    assert!(huge.labels.iter().all(|l| l.at[0].is_finite() && l.at[1].is_finite()));
    let y_of = |prefix: &str| huge.labels.iter().find(|l| l.text.starts_with(prefix)).unwrap().at[1];
    assert!((y_of("A ") - y_of("B ")).abs() > 100.0, "flows should stay proportional");

    let four_col = "sankey-beta\nA,B,10\nB,C,10\nC,D,10";
    for max_width in [f32::NAN, f32::NEG_INFINITY, 34.0, f32::MAX] {
        let p = DiagramStyle { max_width, ..paint }.min_scale(0.0);
        let s = crate::scene(four_col, &p, None).unwrap();
        super::super::tests::assert_finite_scene(&s, &format!("sankey max_width={max_width}"));
        if max_width == f32::MAX {
            let x_of = |prefix: &str| s.labels.iter().find(|l| l.text.starts_with(prefix)).unwrap().at[0];
            assert!(x_of("A ") < x_of("B ") && x_of("B ") < x_of("C ") && x_of("C ") < x_of("D "));
        }
    }
}
