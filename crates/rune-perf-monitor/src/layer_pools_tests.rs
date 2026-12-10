//! `memory.residency.layerPools` export: absent, measured zero, per-class rows, and no residency.

use rune::render::residency::{LayerSurfaceClass, LayerSurfacePools, LayerTally, ResidencySample};
use rune::render::{ResourceOwner, WindowResidency};

use super::*;

/// Parsed JSON that keeps object key order, so tests can check the stable class order.
#[derive(Debug, PartialEq)]
enum Json {
    Lit,
    Num(String),
    Str(String),
    Arr(Vec<Json>),
    Obj(Vec<(String, Json)>),
}

impl Json {
    fn get(&self, key: &str) -> &Json {
        match self {
            Self::Obj(m) => m
                .iter()
                .find_map(|(k, v)| (k == key).then_some(v))
                .unwrap_or_else(|| panic!("missing JSON key {key:?}")),
            other => panic!("expected object, got {other:?}"),
        }
    }
    fn has(&self, key: &str) -> bool {
        matches!(self, Self::Obj(m) if m.iter().any(|(k, _)| k == key))
    }
    fn keys(&self) -> Vec<&str> {
        match self {
            Self::Obj(m) => m.iter().map(|(k, _)| k.as_str()).collect(),
            other => panic!("expected object, got {other:?}"),
        }
    }
    fn num(&self) -> u64 {
        match self {
            Self::Num(raw) => raw.parse().expect("unsigned integer"),
            other => panic!("expected number, got {other:?}"),
        }
    }
}

/// Strict parser for the exporter's RFC 8259 output; panics on malformed input, duplicate keys,
/// or trailing bytes.
struct Parser<'a> {
    b: &'a [u8],
    i: usize,
}

impl Parser<'_> {
    fn parse(input: &str) -> Json {
        let mut p = Parser {
            b: input.as_bytes(),
            i: 0,
        };
        let v = p.value();
        p.ws();
        assert_eq!(p.i, p.b.len(), "trailing bytes after JSON value");
        v
    }
    fn ws(&mut self) {
        while matches!(self.b.get(self.i), Some(b' ' | b'\t' | b'\r' | b'\n')) {
            self.i += 1;
        }
    }
    fn peek(&mut self) -> u8 {
        self.ws();
        *self.b.get(self.i).expect("unexpected end of JSON")
    }
    fn eat(&mut self, c: u8) {
        assert_eq!(self.peek(), c, "expected {:?} at {}", c as char, self.i);
        self.i += 1;
    }
    fn value(&mut self) -> Json {
        match self.peek() {
            b'{' => {
                self.eat(b'{');
                let mut map: Vec<(String, Json)> = Vec::new();
                if self.peek() == b'}' {
                    self.eat(b'}');
                    return Json::Obj(map);
                }
                loop {
                    let Json::Str(key) = self.value() else {
                        panic!("object key must be a string at {}", self.i);
                    };
                    assert!(map.iter().all(|(k, _)| *k != key), "duplicate key {key:?}");
                    self.eat(b':');
                    let v = self.value();
                    map.push((key, v));
                    if self.peek() == b'}' {
                        self.eat(b'}');
                        return Json::Obj(map);
                    }
                    self.eat(b',');
                }
            }
            b'[' => {
                self.eat(b'[');
                let mut items = Vec::new();
                if self.peek() == b']' {
                    self.eat(b']');
                    return Json::Arr(items);
                }
                loop {
                    items.push(self.value());
                    if self.peek() == b']' {
                        self.eat(b']');
                        return Json::Arr(items);
                    }
                    self.eat(b',');
                }
            }
            b'"' => {
                self.eat(b'"');
                let start = self.i;
                while self.b[self.i] != b'"' {
                    assert!(self.b[self.i] >= 0x20, "raw control byte in string");
                    self.i += if self.b[self.i] == b'\\' { 2 } else { 1 };
                }
                let s = std::str::from_utf8(&self.b[start..self.i]).expect("utf-8 string");
                self.i += 1;
                Json::Str(s.to_owned())
            }
            b't' | b'f' | b'n' => {
                let lits: [&[u8]; 3] = [b"true", b"false", b"null"];
                let rest = &self.b[self.i..];
                let lit = lits
                    .into_iter()
                    .find(|l| rest.starts_with(l))
                    .expect("invalid literal");
                self.i += lit.len();
                Json::Lit
            }
            b'-' | b'0'..=b'9' => {
                let start = self.i;
                self.i += 1;
                while matches!(
                    self.b.get(self.i),
                    Some(b'0'..=b'9' | b'.' | b'e' | b'E' | b'+' | b'-')
                ) {
                    self.i += 1;
                }
                let raw = std::str::from_utf8(&self.b[start..self.i]).expect("utf-8 number");
                Json::Num(raw.to_owned())
            }
            other => panic!("unexpected byte 0x{other:02x} at {}", self.i),
        }
    }
}

const COUNTER_KEYS: [&str; 6] = [
    "allocated",
    "used",
    "pinned",
    "evictable",
    "inFlight",
    "allocations",
];

fn base_export() -> CaptureExport {
    let mon = WindowMonitor::new(MonitorConfig::default()).unwrap();
    mon.capture_export_at(rune::time::now(), ExportMeta::default(), None, "idle")
}

/// One walk: `LayerSurfaces` owner totals plus the matching per-class breakdown, with three
/// nonzero classes and all six counters distinct on `SharedSlabs`.
fn walk() -> (WindowResidency, LayerSurfacePools) {
    let mut snap = WindowResidency::new(4, 21);
    let mut pools = LayerSurfacePools::ZERO;
    let mut tally = LayerTally::new(
        snap.owner_mut(ResourceOwner::LayerSurfaces),
        Some(&mut pools),
    );
    tally.add_pinned(LayerSurfaceClass::ActiveMonolithic, 4096, 3072, 1);
    tally.add_evictable(LayerSurfaceClass::Spare, 8192, 0, 2);
    tally.attribute(LayerSurfaceClass::SharedSlabs, |o| {
        o.add_classified(9000, 700, 500, 300, 200, 3);
    });
    (snap, pools)
}

#[test]
fn layer_pools_none_keeps_residency_export_byte_identical() {
    let (snap, _) = walk();
    let export = base_export().with_residency(snap);
    let raw = export.to_json_string();
    assert!(!raw.contains("layerPools"));
    assert_eq!(export.layer_pools(), None);

    let cleared = export.clone().with_layer_pools(None);
    assert_eq!(cleared.to_json_string(), raw);
    let owners_only = export
        .clone()
        .with_layer_pools(Some(LayerSurfacePools::ZERO))
        .with_residency_sample(ResidencySample::owners(snap));
    assert_eq!(owners_only.layer_pools(), None);
    assert_eq!(owners_only.to_json_string(), raw);

    let mut reset = export.clone();
    reset.set_layer_pools(Some(LayerSurfacePools::ZERO));
    reset.set_layer_pools(None);
    assert_eq!(reset.to_json_string(), raw);
    assert!(
        !Parser::parse(&raw)
            .get("memory")
            .get("residency")
            .has("layerPools")
    );
}

#[test]
fn layer_pools_zero_writes_measured_empty_object() {
    let empty = WindowResidency::new(4, 21);
    let export = base_export()
        .with_residency_sample(ResidencySample::new(empty, Some(LayerSurfacePools::ZERO)));
    assert_eq!(export.layer_pools(), Some(LayerSurfacePools::ZERO));

    let raw = export.to_json_string();
    assert!(raw.contains("\n      },\n      \"layerPools\": {}\n    }"));
    let residency = Parser::parse(&raw)
        .get("memory")
        .get("residency")
        .get("layerPools");
    assert_eq!(*residency, Json::Obj(Vec::new()));
}

#[test]
fn layer_pools_nonzero_classes_write_every_counter_in_slot_order() {
    let (snap, pools) = walk();
    let export = base_export().with_residency_sample(ResidencySample::new(snap, Some(pools)));
    assert_eq!(export.residency(), Some(snap));
    assert_eq!(export.layer_pools(), Some(pools));

    let raw = export.to_json_string();
    assert!(raw.contains(
        "\"spare\": { \"allocated\": 8192, \"used\": 0, \"pinned\": 0, \"evictable\": 8192, \"inFlight\": 0, \"allocations\": 2 }"
    ));
    let parsed = Parser::parse(&raw);
    let residency = parsed.get("memory").get("residency");
    assert_eq!(
        residency.keys(),
        [
            "deviceEpoch",
            "windowId",
            "gpuLogical",
            "cpuHeap",
            "owners",
            "layerPools"
        ]
    );
    let json_pools = residency.get("layerPools");
    assert_eq!(
        json_pools.keys(),
        ["active_monolithic", "spare", "shared_slabs"]
    );

    let mut sum = [0u64; 6];
    for (class, r) in pools.iter() {
        if !json_pools.has(class.as_str()) {
            assert_eq!(r, rune::render::OwnerResidency::ZERO, "{}", class.as_str());
            continue;
        }
        let row = json_pools.get(class.as_str());
        assert_eq!(row.keys(), COUNTER_KEYS);
        let want = [
            r.allocated_bytes,
            r.used_bytes,
            r.pinned_bytes,
            r.evictable_bytes,
            r.in_flight_bytes,
            u64::from(r.allocations),
        ];
        for ((key, want), total) in COUNTER_KEYS.iter().zip(want).zip(&mut sum) {
            assert_eq!(row.get(key).num(), want, "{}.{key}", class.as_str());
            *total += want;
        }
    }
    assert_eq!(
        json_pools.get("shared_slabs").get("inFlight").num(),
        200,
        "all six counters distinct on shared_slabs"
    );
    // The class rows reconcile with the `layer_surfaces` owner row from the same walk.
    let owner = residency.get("owners").get("layer_surfaces");
    for (key, total) in COUNTER_KEYS.iter().zip(sum) {
        assert_eq!(owner.get(key).num(), total, "layer_surfaces.{key}");
    }
}

#[test]
fn layer_pools_without_residency_writes_nothing() {
    let (_, pools) = walk();
    let plain = base_export();
    let raw = plain.to_json_string();
    let with_pools = plain.clone().with_layer_pools(Some(pools));
    assert_eq!(with_pools.layer_pools(), Some(pools));
    assert_eq!(with_pools.residency(), None);
    assert_eq!(with_pools.to_json_string(), raw);
    assert!(!raw.contains("layerPools") && !raw.contains("\"residency\""));
    assert!(!Parser::parse(&raw).get("memory").has("residency"));
}
