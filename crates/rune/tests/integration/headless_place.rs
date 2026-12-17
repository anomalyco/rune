use rune::*;

static HANDLE: std::sync::OnceLock<AppHandle<()>> = std::sync::OnceLock::new();

fn view(_: &(), _: &mut Cx<()>) -> El { el() }

fn placed(app: App<()>, name: &str) -> rune_json::Value {
    let dir = std::env::temp_dir().join(format!("rune-headless-place-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let (script, tree) = (dir.join("desktop.json"), dir.join("tree.json"));
    std::fs::write(&script, r#"{
        "displays": [{"id": 1, "frame": [0, 0, 1512, 982], "scale": 2, "primary": true},
                     {"id": 2, "frame": [1512, 0, 1920, 1080], "scale": 1}],
        "pointer": [2000, 400]
    }"#).unwrap();
    app.args(["--script", script.to_str().unwrap(), "--tree", tree.to_str().unwrap()].map(String::from)).try_run().unwrap();
    let tree = rune_json::parse_owned(&std::fs::read_to_string(&tree).unwrap()).unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
    tree["placed"].clone()
}

fn assert_placed(got: &rune_json::Value, t: f64, display: u64, frame: [f64; 4]) {
    assert!(got.is_object() && got.len() == 3, "unexpected placed record: {got}");
    assert_eq!(got["t"].as_f64(), Some(t));
    assert_eq!(got["display"], display);
    assert_eq!(got["frame"], rune_json::json!(frame));
}

#[test]
fn headless_place_resolves_against_scripted_displays() {
    if !rune::render::Gpu::test_adapter_available() { return; }
    let app = App::new(AppSpec::new("place", (600.0, 80.0), || (), view));
    app.handle().place(DisplayTarget::UnderPointer,
        OverlayPlacement::Edge { edge: ScreenEdge::Top, margin: 160.0, align: Align::Center, inset: 0.0 });
    assert_placed(&placed(app, "handle"), 0.0, 2, [2172.0, 160.0, 600.0, 80.0]);

    // poll runs inside the snapshot frame; its placement must still be recorded.
    fn poll(_: &mut (), _: f64, _: &mut Tx) -> bool {
        HANDLE.get().unwrap().place(DisplayTarget::Primary, OverlayPlacement::FullScreen);
        false
    }
    let app = App::new(AppSpec { poll: Some(poll), ..AppSpec::new("poll", (600.0, 80.0), || (), view) });
    HANDLE.set(app.handle()).ok().unwrap();
    assert_placed(&placed(app, "poll"), 0.0, 1, [0.0, 0.0, 1512.0, 982.0]);
}

#[test]
fn display_id_from_raw_is_constructible_from_external_tests() {
    use std::collections::BTreeMap;

    let a = DisplayId::from_raw(1);
    let b = DisplayId::from_raw(2);
    assert_ne!(a, b);
    assert_eq!(a, DisplayId::from_raw(1));
    assert_eq!(a.raw(), Some(1));
    assert_eq!(b.raw(), Some(2));
    assert_eq!(a.native_id(), None);
    assert_ne!(DisplayTarget::Id(a.clone()), DisplayTarget::Id(b.clone()));

    #[allow(clippy::mutable_key_type)]
    let mut overlays = BTreeMap::new();
    overlays.insert(a.clone(), "primary-overlay");
    overlays.insert(b.clone(), "secondary-overlay");
    assert_eq!(overlays.get(&DisplayId::from_raw(1)), Some(&"primary-overlay"));
    assert_eq!(overlays.get(&DisplayId::from_raw(2)), Some(&"secondary-overlay"));

    let display = Display {
        id: Some(b),
        name: Some("External".into()),
        position: (1920, 0),
        size: (2560, 1440),
        scale: 2.0,
        primary: false,
    };
    assert_eq!(display.id.as_ref().and_then(DisplayId::raw), Some(2));
    assert_eq!(display.native_id(), None);
    assert_eq!(display.work_area(), ((1920, 0), (2560, 1440)));
    assert!(!display.wide_color());
}
