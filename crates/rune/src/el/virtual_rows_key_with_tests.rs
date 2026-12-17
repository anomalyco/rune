use std::borrow::Cow;
use std::fmt::Write as _;

use crate::{Cx, El, Env, GrowthSpec, Runtime, ScrollSpec, col, text};

struct KeyWithState {
    count: usize,
    prefix: &'static str,
    long_every: usize,
    use_with: bool,
    append_only: bool,
    version: Option<u32>,
    override_idx: Option<(usize, &'static str)>,
}

fn format_key_into(s: &KeyWithState, i: usize, buf: &mut String) {
    buf.clear();
    if let Some((idx, custom)) = s.override_idx
        && idx == i
    {
        buf.push_str(custom);
        return;
    }
    if s.long_every > 0 && i.is_multiple_of(s.long_every) {
        write!(buf, "{}-spilled-long-virtual-row-key-{i:04}", s.prefix).unwrap();
    } else {
        write!(buf, "{}{i}", s.prefix).unwrap();
    }
}

fn key_with_view(s: &KeyWithState, _: &mut Cx<KeyWithState>) -> El {
    let mut list = col().key("rows").w_full().growth(GrowthSpec::default());
    list = if s.use_with {
        list.virtual_rows_key_with(
            s.count,
            20.0,
            |s: &KeyWithState, i, emit| {
                if let Some((idx, custom)) = s.override_idx
                    && idx == i
                {
                    emit(custom);
                    return;
                }
                if s.long_every > 0 && i.is_multiple_of(s.long_every) {
                    let mut buf = String::new();
                    format_key_into(s, i, &mut buf);
                    emit(&buf);
                } else {
                    let mut stack = [0u8; 32];
                    let p = s.prefix.as_bytes();
                    stack[..p.len()].copy_from_slice(p);
                    let mut n = i;
                    let mut digits = [0u8; 20];
                    let mut d = digits.len();
                    loop {
                        d -= 1;
                        digits[d] = b'0' + (n % 10) as u8;
                        n /= 10;
                        if n == 0 {
                            break;
                        }
                    }
                    let dlen = digits.len() - d;
                    stack[p.len()..p.len() + dlen].copy_from_slice(&digits[d..]);
                    let k = std::str::from_utf8(&stack[..p.len() + dlen]).unwrap();
                    emit(k);
                }
            },
            |_: &KeyWithState, i| text(format!("row {i}")).h(20.0),
        )
    } else {
        list.virtual_rows(
            s.count,
            20.0,
            |s: &KeyWithState, i| {
                let mut buf = String::new();
                format_key_into(s, i, &mut buf);
                Cow::Owned(buf)
            },
            |_: &KeyWithState, i| text(format!("row {i}")).h(20.0),
        )
    };
    if let Some(v) = s.version {
        list = list.virtual_rows_version(v);
    }
    if s.append_only {
        list = list.virtual_rows_append_only();
    }
    col()
        .key("scroll")
        .w_full()
        .h_full()
        .scroll(ScrollSpec { stick_bottom: false })
        .child(list)
}

fn settle(rt: &mut Runtime<KeyWithState>) {
    rt.frame(0.0);
    for _ in 0..8 {
        rt.frame(1.0 / 60.0);
    }
}

fn mounted_row_rects(rt: &Runtime<KeyWithState>) -> Vec<(String, [f32; 4])> {
    let mut rows: Vec<_> = rt
        .elements()
        .into_iter()
        .filter(|e| e.path.starts_with("scroll/rows/") && !e.exiting)
        .filter_map(|e| Some((e.key?, e.rect)))
        .collect();
    rows.sort_by(|a, b| a.0.cmp(&b.0));
    rows
}

#[test]
fn virtual_rows_key_with_matches_virtual_rows_keys_and_layout() {
    let make = |use_with: bool| {
        Runtime::new(
            KeyWithState {
                count: 180,
                prefix: "df0.n",
                long_every: 45,
                use_with,
                append_only: false,
                version: None,
                override_idx: None,
            },
            key_with_view,
            (320.0, 240.0),
            Env::default(),
        )
    };

    let mut rt_cow = make(false);
    let mut rt_with = make(true);
    settle(&mut rt_cow);
    settle(&mut rt_with);

    {
        let v_cow = &rt_cow.commit.virtuals()["scroll/rows"];
        let v_with = &rt_with.commit.virtuals()["scroll/rows"];
        assert_eq!(v_with.keys, v_cow.keys);
        assert_eq!(v_with.range, v_cow.range);
        assert_eq!(v_with.extent(), v_cow.extent());
        // Short keys stay inline (zero heap bytes); long keys spill identically.
        assert!(v_with.keys[1].is_inline());
        assert_eq!(v_with.keys[1].heap_bytes(), 0);
        assert!(!v_with.keys[0].is_inline());
        assert_eq!(v_with.keys[0].as_str(), v_cow.keys[0].as_str());
    }
    assert_eq!(mounted_row_rects(&rt_with), mounted_row_rects(&rt_cow));

    // Unchanged keys hit `all_keys_match == true` without rekeying.
    let gen_before = rt_with.commit.virtuals()["scroll/rows"].keys_gen();
    rt_with.update(|_, _| {});
    rt_with.frame(1.0 / 60.0);
    assert_eq!(rt_with.commit.virtuals()["scroll/rows"].keys_gen(), gen_before);

    // Changing keys triggers full rekey matching `virtual_rows`.
    rt_cow.update(|s, _| s.prefix = "df1.o");
    rt_with.update(|s, _| s.prefix = "df1.o");
    for _ in 0..4 {
        rt_cow.frame(1.0 / 60.0);
        rt_with.frame(1.0 / 60.0);
    }
    assert_eq!(
        rt_with.commit.virtuals()["scroll/rows"].keys,
        rt_cow.commit.virtuals()["scroll/rows"].keys
    );
    assert_eq!(mounted_row_rects(&rt_with), mounted_row_rects(&rt_cow));
}

#[test]
fn virtual_rows_key_with_supports_append_only_and_broken_prefix_fallback() {
    let make = |use_with: bool| {
        Runtime::new(
            KeyWithState {
                count: 100,
                prefix: "df0.c",
                long_every: 0,
                use_with,
                append_only: true,
                version: Some(1),
                override_idx: None,
            },
            key_with_view,
            (320.0, 240.0),
            Env::default(),
        )
    };

    let mut rt_cow = make(false);
    let mut rt_with = make(true);
    settle(&mut rt_cow);
    settle(&mut rt_with);

    // Valid append-only growth.
    rt_cow.update(|s, _| s.count = 125);
    rt_with.update(|s, _| s.count = 125);
    for _ in 0..4 {
        rt_cow.frame(1.0 / 60.0);
        rt_with.frame(1.0 / 60.0);
    }
    assert_eq!(
        rt_with.commit.virtuals()["scroll/rows"].keys,
        rt_cow.commit.virtuals()["scroll/rows"].keys
    );
    assert!(rt_with.commit.virtuals()["scroll/rows"].keys.iter().all(|k| k.is_inline()));

    // Broken prefix alongside append falls back cleanly to full rekey via `key_mismatch`.
    rt_cow.update(|s, _| {
        s.override_idx = Some((0, "changed-0"));
        s.count = 130;
    });
    rt_with.update(|s, _| {
        s.override_idx = Some((0, "changed-0"));
        s.count = 130;
    });
    for _ in 0..4 {
        rt_cow.frame(1.0 / 60.0);
        rt_with.frame(1.0 / 60.0);
    }
    assert_eq!(
        rt_with.commit.virtuals()["scroll/rows"].keys,
        rt_cow.commit.virtuals()["scroll/rows"].keys
    );
    assert_eq!(rt_with.commit.virtuals()["scroll/rows"].keys[0].as_str(), "changed-0");
    assert_eq!(mounted_row_rects(&rt_with), mounted_row_rects(&rt_cow));
}

fn emit_stack_prefixed_key(prefix: &str, i: usize, emit: &mut dyn FnMut(&str)) {
    let mut stack = [0u8; 32];
    let p = prefix.as_bytes();
    stack[..p.len()].copy_from_slice(p);
    let mut n = i;
    let mut digits = [0u8; 20];
    let mut d = digits.len();
    loop {
        d -= 1;
        digits[d] = b'0' + (n % 10) as u8;
        n /= 10;
        if n == 0 {
            break;
        }
    }
    let dlen = digits.len() - d;
    stack[p.len()..p.len() + dlen].copy_from_slice(&digits[d..]);
    emit(std::str::from_utf8(&stack[..p.len() + dlen]).unwrap());
}

#[test]
fn virtual_rows_erased_key_with_matches_erased_and_handles_append_only_and_empty() {
    use crate::states::StateRef;

    fn erased_view(s: &KeyWithState, _: &mut Cx<KeyWithState>) -> El {
        let mut list = col().key("rows").w_full().growth(GrowthSpec::default());
        list = if s.use_with {
            list.virtual_rows_erased_key_with(
                s.count,
                20.0,
                |sr: StateRef<'_>, i, emit| {
                    let st = sr.downcast::<KeyWithState>();
                    if let Some((idx, custom)) = st.override_idx
                        && idx == i
                    {
                        if !custom.is_empty() {
                            emit(custom);
                        }
                        return;
                    }
                    if st.long_every > 0 && i.is_multiple_of(st.long_every) {
                        let mut buf = String::new();
                        format_key_into(st, i, &mut buf);
                        emit(&buf);
                    } else {
                        emit_stack_prefixed_key(st.prefix, i, emit);
                    }
                },
                |_, i| text(format!("row {i}")).h(20.0),
            )
        } else {
            list.virtual_rows_erased(
                s.count,
                20.0,
                |sr: StateRef<'_>, i| {
                    let mut buf = String::new();
                    format_key_into(sr.downcast::<KeyWithState>(), i, &mut buf);
                    Cow::Owned(buf)
                },
                |_, i| text(format!("row {i}")).h(20.0),
            )
        };
        if let Some(v) = s.version {
            list = list.virtual_rows_version(v);
        }
        if s.append_only {
            list = list.virtual_rows_append_only();
        }
        col().key("scroll").w_full().h_full().scroll(ScrollSpec { stick_bottom: false }).child(list)
    }

    let make = |use_with: bool| {
        Runtime::new(
            KeyWithState {
                count: 140,
                prefix: "er0.n",
                long_every: 40,
                use_with,
                append_only: false,
                version: None,
                override_idx: None,
            },
            erased_view,
            (320.0, 240.0),
            Env::default(),
        )
    };
    let mut rt_cow = make(false);
    let mut rt_with = make(true);
    settle(&mut rt_cow);
    settle(&mut rt_with);
    {
        let v_cow = &rt_cow.commit.virtuals()["scroll/rows"];
        let v_with = &rt_with.commit.virtuals()["scroll/rows"];
        assert_eq!(v_with.keys, v_cow.keys);
        assert_eq!(v_with.extent(), v_cow.extent());
        assert!(v_with.keys[1].is_inline());
        assert_eq!(v_with.keys[1].heap_bytes(), 0);
        assert!(!v_with.keys[0].is_inline());
    }
    assert_eq!(mounted_row_rects(&rt_with), mounted_row_rects(&rt_cow));

    // Unchanged commit skips rekeying; append-only growth matches `virtual_rows_erased`.
    let gen0 = rt_with.commit.virtuals()["scroll/rows"].keys_gen();
    rt_with.update(|_, _| {});
    rt_with.frame(1.0 / 60.0);
    assert_eq!(rt_with.commit.virtuals()["scroll/rows"].keys_gen(), gen0);

    for rt in [&mut rt_cow, &mut rt_with] {
        rt.update(|s, _| {
            s.append_only = true;
            s.version = Some(1);
            s.count = 160;
        });
        for _ in 0..4 {
            rt.frame(1.0 / 60.0);
        }
    }
    assert_eq!(rt_with.commit.virtuals()["scroll/rows"].keys, rt_cow.commit.virtuals()["scroll/rows"].keys);

    // Un-invoked `emit` defaults to `""` and triggers broken-prefix fallback when replacing row 0.
    for rt in [&mut rt_cow, &mut rt_with] {
        rt.update(|s, _| {
            s.override_idx = Some((0, ""));
            s.count = 165;
        });
        for _ in 0..4 {
            rt.frame(1.0 / 60.0);
        }
    }
    assert_eq!(rt_with.commit.virtuals()["scroll/rows"].keys[0].as_str(), "");
    assert_eq!(rt_with.commit.virtuals()["scroll/rows"].keys, rt_cow.commit.virtuals()["scroll/rows"].keys);
}

#[test]
fn virtual_cols_and_grid_erased_key_with_match_cow_counterparts() {
    use crate::states::StateRef;
    use crate::{el, row};

    struct S {
        count: usize,
        tag: &'static str,
    }
    let build_cols = |s: &S, _: &mut Cx<S>| {
        let strip = col().key("cols").h_full().gap(4.0).virtual_cols_erased_key_with(
            s.count,
            60.0,
            |sr: StateRef<'_>, i, emit| emit_stack_prefixed_key(sr.downcast::<S>().tag, i, emit),
            |_, _| el().size(60.0, 40.0),
        );
        assert_eq!(strip.style.flex_direction(), rune_layout::prelude::FlexDirection::Row);
        row().key("scroll").size(300.0, 60.0).scroll_x().child(strip)
    };
    let mut rt_c = Runtime::new(S { count: 40, tag: "c" }, build_cols, (300.0, 60.0), Env::default());
    rt_c.frame(0.0);
    for _ in 0..4 {
        rt_c.frame(1.0 / 60.0);
    }
    let vc = &rt_c.commit.virtuals()["scroll/cols"];
    assert_eq!(vc.keys.len(), 40);
    assert_eq!(vc.keys[3].as_str(), "c3");
    assert!(vc.keys.iter().all(|k| k.is_inline()));

    let probe = col().virtual_grid_cols(3).virtual_grid_erased_key_with(
        12,
        (f32::NAN, -5.0),
        |_, i, emit| emit_stack_prefixed_key("g", i, emit),
        |_, _| el(),
    );
    let spec = probe.cold.virtual_grid.expect("grid spec");
    assert_eq!(spec.cell_w, 1.0);
    assert_eq!(spec.cols, Some(3));
    assert_eq!(probe.cold.virtual_estimate, Some(1.0));

    let build_grid = |s: &S, _: &mut Cx<S>| {
        col().key("scroll").size(240.0, 160.0).scroll(ScrollSpec { stick_bottom: false }).child(
            col().key("grid").w_full().gap(4.0).virtual_grid_erased_key_with(
                s.count,
                (72.0, 48.0),
                |sr: StateRef<'_>, i, emit| emit_stack_prefixed_key(sr.downcast::<S>().tag, i, emit),
                |_, _| el().size(72.0, 48.0),
            ),
        )
    };
    let mut rt_g = Runtime::new(S { count: 30, tag: "g" }, build_grid, (240.0, 160.0), Env::default());
    rt_g.frame(0.0);
    for _ in 0..4 {
        rt_g.frame(1.0 / 60.0);
    }
    let vg = &rt_g.commit.virtuals()["scroll/grid"];
    assert_eq!(vg.keys.len(), 30);
    assert_eq!(vg.keys[7].as_str(), "g7");
    assert!(vg.keys.iter().all(|k| k.is_inline()));
}
