#![cfg(feature = "tt-hinting")]

mod common;

use common::{Cmd, Sink, base_tables, build_sfnt, pi16, pi32, pu16, pu32};
use rune_font::hint::{
    DefTable, FuncDef, GraphicsState, ON_CURVE, ONE_14, ProgramKind, RetainedState, Vm, Zone,
};
use rune_font::{
    F2Dot14, F26Dot6, FontRef, GlyphId, GlyphScratch, HintError, HintInstance, HintMode, Point26,
    PointI32, SFNT_TRUETYPE, outline_glyph_hinted, tags,
};

fn make_zone(count: usize) -> Zone {
    let mut z = Zone::new();
    for i in 0..count {
        let p = Point26::new(F26Dot6(i as i32 * 64), F26Dot6::ZERO);
        z.orig.push(p);
        z.cur.push(p);
        z.unscaled.push(PointI32::new(i as i32 * 64, 0));
        z.tags.push(ON_CURVE);
    }
    if count > 0 {
        z.contours.push((count - 1) as u16);
    }
    z
}

fn build_triangle_glyph(ins: &[u8]) -> Vec<u8> {
    let mut g = Vec::new();
    pi16(&mut g, 1); // numContours
    pi16(&mut g, 0); // xMin
    pi16(&mut g, 0); // yMin
    pi16(&mut g, 100); // xMax
    pi16(&mut g, 100); // yMax
    pu16(&mut g, 2); // endPtsOfContours[0]
    pu16(&mut g, ins.len() as u16);
    g.extend_from_slice(ins);
    g.extend_from_slice(&[0x31, 0x33, 0x27, 100, 50, 100]);
    while g.len() % 4 != 0 {
        g.push(0);
    }
    g
}

fn build_pair_composite(child_gid: u16) -> Vec<u8> {
    const ARGS_ARE_XY_VALUES: u16 = 0x0002;
    const MORE_COMPONENTS: u16 = 0x0020;
    let mut g = Vec::new();
    pi16(&mut g, -1); // composite
    pi16(&mut g, 0);
    pi16(&mut g, 0);
    pi16(&mut g, 100);
    pi16(&mut g, 100);
    pu16(&mut g, ARGS_ARE_XY_VALUES | MORE_COMPONENTS);
    pu16(&mut g, child_gid);
    g.extend_from_slice(&[0, 0]);
    pu16(&mut g, ARGS_ARE_XY_VALUES);
    pu16(&mut g, child_gid);
    g.extend_from_slice(&[0, 0]);
    while g.len() % 4 != 0 {
        g.push(0);
    }
    g
}

fn build_maxp_v1(num_glyphs: u16, max_storage: u16, max_stack: u16, max_ins: u16) -> Vec<u8> {
    let mut m = Vec::new();
    pu32(&mut m, 0x0001_0000);
    pu16(&mut m, num_glyphs);
    for v in [3u16, 1, 0, 0, 2, 0, max_storage, 0, 0, max_stack, max_ins, 0, 0] {
        pu16(&mut m, v);
    }
    m
}

fn build_fvar_1axis() -> Vec<u8> {
    let mut f = Vec::new();
    for v in [1u16, 0, 16, 2, 1, 20, 0, 4] {
        pu16(&mut f, v);
    }
    f.extend_from_slice(b"wght");
    pi32(&mut f, 100 << 16);
    pi32(&mut f, 400 << 16);
    pi32(&mut f, 900 << 16);
    pu16(&mut f, 0);
    pu16(&mut f, 256);
    f
}

fn build_hvar_long_lsb(adv_delta: i32, lsb_delta: i32) -> Vec<u8> {
    let mut ivs = Vec::new();
    pu16(&mut ivs, 1); // format
    pu32(&mut ivs, 12); // regionListOffset
    pu16(&mut ivs, 1); // itemVariationDataCount
    pu32(&mut ivs, 22); // subtable[0] offset (12 + 10)
    // RegionList: 1 axis, 1 region [0, 1.0, 1.0].
    pu16(&mut ivs, 1);
    pu16(&mut ivs, 1);
    pi16(&mut ivs, 0);
    pi16(&mut ivs, 16384);
    pi16(&mut ivs, 16384);
    // ItemVariationData: 2 items, LONG_WORDS (0x8000) | 1 word delta, 1 region.
    pu16(&mut ivs, 2);
    pu16(&mut ivs, 0x8001);
    pu16(&mut ivs, 1);
    pu16(&mut ivs, 0);
    pi32(&mut ivs, adv_delta);
    pi32(&mut ivs, lsb_delta);

    // Format 0 DeltaSetIndexMap: 4-byte header + 1-byte entry = 5 bytes each.
    let adv_map = [0u8, 0, 0, 1, 0];
    let lsb_map = [0u8, 0, 0, 1, 1];
    let map_off = 20 + ivs.len() as u32;
    let lsb_off = map_off + adv_map.len() as u32;

    let mut hvar = Vec::new();
    pu16(&mut hvar, 1);
    pu16(&mut hvar, 0);
    pu32(&mut hvar, 20);
    pu32(&mut hvar, map_off);
    pu32(&mut hvar, lsb_off);
    pu32(&mut hvar, 0);
    hvar.extend_from_slice(&ivs);
    hvar.extend_from_slice(&adv_map);
    hvar.extend_from_slice(&lsb_map);
    hvar
}

fn pack_short_glyf(glyphs: &[&[u8]]) -> (Vec<u8>, Vec<u8>) {
    let mut glyf = Vec::new();
    let mut loca = Vec::new();
    for g in glyphs {
        pu16(&mut loca, (glyf.len() / 2) as u16);
        glyf.extend_from_slice(g);
    }
    pu16(&mut loca, (glyf.len() / 2) as u16);
    (loca, glyf)
}

#[test]
fn hvar_long_word_extremes_and_extreme_projection_never_overflow() {
    let mut gs = GraphicsState::default();
    gs.proj_vector = PointI32::new(i32::MIN, i32::MIN);
    gs.freedom_vector = PointI32::new(i32::MIN, i32::MIN);
    gs.update_projection_state();
    assert_eq!(gs.fdotp, ONE_14);

    let tri = build_triangle_glyph(&[]);
    let (loca, glyf) = pack_short_glyf(&[&tri, &[]]);
    let mut scratch = GlyphScratch::new();
    let coords = [F2Dot14::ONE];

    for (adv_delta, lsb_delta) in [(i32::MAX, i32::MIN), (i32::MIN, i32::MAX)] {
        let mut tables = base_tables(2, &[], &[500, 500]);
        tables.retain(|(t, _)| *t != tags::MAXP);
        tables.push((tags::MAXP, build_maxp_v1(2, 0, 16, 0)));
        tables.push((tags::LOCA, loca.clone()));
        tables.push((tags::GLYF, glyf.clone()));
        tables.push((tags::FVAR, build_fvar_1axis()));
        tables.push((tags::HVAR, build_hvar_long_lsb(adv_delta, lsb_delta)));
        let sfnt = build_sfnt(SFNT_TRUETYPE, tables);
        let font = FontRef::from_data(&sfnt).unwrap();
        for mode in [HintMode::Vertical, HintMode::Mono] {
            let inst = HintInstance::new(&font, 16.0, &coords, mode).unwrap();
            for gid in [GlyphId(0), GlyphId(1)] {
                let mut sink = Sink::default();
                let metrics =
                    outline_glyph_hinted(&font, &inst, gid, &mut scratch, &mut sink).unwrap();
                assert!(metrics.advance_width.is_finite());
            }
        }
    }
}

#[test]
fn sloop_shz_iup_and_linear_fdef_scan_charge_elementary_work() {
    let mut stack = [0i32; 256];
    let mut cvt = [0i32; 4];
    let mut storage = [0i32; 4];
    let mut twilight = Zone::new();
    let mut glyph = make_zone(256);
    let mut fdefs = vec![FuncDef::default(); 512];
    fdefs[0] = FuncDef {
        start: 0,
        end: 1,
        key: 1000,
        program: ProgramKind::Font,
        active: true,
    };
    fdefs[3] = FuncDef {
        start: 0,
        end: 1,
        key: 3,
        program: ProgramKind::Font,
        active: true,
    };
    fdefs[511] = FuncDef {
        start: 0,
        end: 1,
        key: 4,
        program: ProgramKind::Font,
        active: true,
    };
    let idefs = vec![FuncDef::default(); 256];
    let fpgm = [0x2Du8]; // ENDF

    let mut vm = Vm::new(
        RetainedState::new(HintMode::Vertical, 1 << 16, 16),
        &mut stack,
        &mut cvt,
        &mut storage,
        &mut twilight,
        &mut glyph,
        DefTable::Ref(&fdefs),
        DefTable::Ref(&idefs),
        &[],
        0,
    );
    vm.graphics.pedantic = false;
    vm.max_instructions = 1_000;

    // PUSHW 32767, DUP, ADD, SLOOP sets loop_counter = 65534 (32767 * 2).
    let sloop_alignrp = [0xB8, 0x7F, 0xFF, 0x20, 0x60, 0x17, 0x3C];
    assert_eq!(
        vm.run(ProgramKind::Glyph, &fpgm, &[], &sloop_alignrp, false),
        Err(HintError::InstructionBudgetExceeded)
    );

    // Post-IUP SLOOP 65534 + FLIPPT must charge before its early-pop loop.
    let post_iup_flippt = [0x30, 0x31, 0xB8, 0x7F, 0xFF, 0x20, 0x60, 0x17, 0x80];
    assert_eq!(
        vm.run(ProgramKind::Glyph, &fpgm, &[], &post_iup_flippt, false),
        Err(HintError::InstructionBudgetExceeded)
    );

    // SHP, SHPIX, and IP also charge SLOOP repetitions.
    for code in [
        &[0xB8, 0x7F, 0xFF, 0x20, 0x60, 0x17, 0x32][..],
        &[0xB8, 0x7F, 0xFF, 0x20, 0x60, 0x17, 0xB0, 64, 0x38][..],
        &[0xB8, 0x7F, 0xFF, 0x20, 0x60, 0x17, 0x39][..],
    ] {
        assert_eq!(
            vm.run(ProgramKind::Glyph, &fpgm, &[], code, false),
            Err(HintError::InstructionBudgetExceeded)
        );
    }

    // SHZ, SHC, FLIPRGON, and IUP[Y] charge per point in the 256-point glyph.
    vm.max_instructions = 100;
    for code in [
        &[0xB0, 0, 0x36][..],       // SHZ[0]
        &[0xB0, 0, 0x34][..],       // SHC[0]
        &[0xB1, 0, 250, 0x81][..],  // FLIPRGON 0..=250
        &[0x30][..],                // IUP[Y]
    ] {
        assert_eq!(
            vm.run(ProgramKind::Glyph, &fpgm, &[], code, false),
            Err(HintError::InstructionBudgetExceeded)
        );
    }

    // Inverted (including low == high + 1) and negative FLIPRGON ranges are rejected.
    assert_eq!(
        vm.run(ProgramKind::Glyph, &fpgm, &[], &[0xB1, 6, 5, 0x81], false),
        Err(HintError::InvalidPointIndex(6))
    );
    assert_eq!(
        vm.run(ProgramKind::Glyph, &fpgm, &[], &[0xB1, 10, 5, 0x81], false),
        Err(HintError::InvalidPointIndex(10))
    );
    assert_eq!(
        vm.run(
            ProgramKind::Glyph,
            &fpgm,
            &[],
            &[0xB8, 0xFF, 0xFE, 0xB0, 5, 0x81],
            false
        ),
        Err(HintError::InvalidPointIndex((-2i32) as usize))
    );
    assert_eq!(
        vm.run(
            ProgramKind::Glyph,
            &fpgm,
            &[],
            &[0xB0, 0, 0xB8, 0xFF, 0xFF, 0x81],
            false
        ),
        Err(HintError::InvalidPointIndex(0))
    );
    assert_eq!(
        vm.run(
            ProgramKind::Glyph,
            &fpgm,
            &[],
            &[0xB0, 0, 0xB8, 0xFF, 0xFE, 0x81],
            false
        ),
        Err(HintError::InvalidPointIndex(0))
    );
    assert_eq!(
        vm.run(ProgramKind::Glyph, &fpgm, &[], &[0xB1, 5, 5, 0x81], false),
        Ok(())
    );

    // DELTAP1 and DELTAC1 charge per delta pair.
    vm.max_instructions = 50;
    for op in [0x5Du8, 0x73] {
        let mut code = vec![0x40, 201];
        code.resize(2 + 200, 0);
        code.push(100);
        code.push(op);
        assert_eq!(
            vm.run(ProgramKind::Glyph, &fpgm, &[], &code, false),
            Err(HintError::InstructionBudgetExceeded)
        );
    }

    // Non-direct FDEF hit and miss and IDEF miss charge reverse-scan steps before returning.
    vm.max_instructions = 100;
    assert_eq!(
        vm.run(ProgramKind::Glyph, &fpgm, &[], &[0xB8, 0x03, 0xE8, 0x2B], false),
        Err(HintError::InstructionBudgetExceeded)
    );
    assert_eq!(
        vm.run(ProgramKind::Glyph, &fpgm, &[], &[0xB8, 0x03, 0xE9, 0x2B], false),
        Err(HintError::InstructionBudgetExceeded)
    );
    assert_eq!(
        vm.run(ProgramKind::Glyph, &fpgm, &[], &[0x7B], false),
        Err(HintError::InstructionBudgetExceeded)
    );

    // Direct-index FDEF hit costs 1 step (3 total); in-bounds miss + first reverse hit costs 2 (4 total).
    vm.max_instructions = 3;
    assert_eq!(
        vm.run(ProgramKind::Glyph, &fpgm, &[], &[0xB0, 3, 0x2B], false),
        Ok(())
    );
    assert_eq!(
        vm.run(ProgramKind::Glyph, &fpgm, &[], &[0xB0, 4, 0x2B], false),
        Err(HintError::InstructionBudgetExceeded)
    );
    vm.max_instructions = 4;
    assert_eq!(
        vm.run(ProgramKind::Glyph, &fpgm, &[], &[0xB0, 4, 0x2B], false),
        Ok(())
    );
}

#[test]
fn composite_dag_shares_single_glyph_vm_budget() {
    fn build_dag_font(leaf_ins: &[u8], max_storage: u16, max_stack: u16) -> Vec<u8> {
        let leaf = build_triangle_glyph(leaf_ins);
        let comps: Vec<Vec<u8>> = (0..11u16).map(build_pair_composite).collect();
        let mut refs: Vec<&[u8]> = Vec::with_capacity(12);
        refs.push(&leaf);
        for c in &comps {
            refs.push(c);
        }
        let (loca, glyf) = pack_short_glyf(&refs);
        let mut tables = base_tables(12, &[], &[]);
        tables.retain(|(t, _)| *t != tags::MAXP);
        tables.push((
            tags::MAXP,
            build_maxp_v1(12, max_storage, max_stack, leaf_ins.len() as u16),
        ));
        tables.push((tags::LOCA, loca));
        tables.push((tags::GLYF, glyf));
        build_sfnt(SFNT_TRUETYPE, tables)
    }

    fn count_moves_and_shifted(sfnt: &[u8], scratch: &mut GlyphScratch) -> (usize, usize) {
        let font = FontRef::from_data(sfnt).unwrap();
        let inst = HintInstance::new(&font, 16.0, &[], HintMode::Mono).unwrap();
        let mut sink = Sink::default();
        outline_glyph_hinted(&font, &inst, GlyphId(11), scratch, &mut sink).unwrap();
        let mut moves = 0;
        let mut shifted = 0;
        for cmd in &sink.cmds {
            if let Cmd::Move(_, y) = *cmd {
                moves += 1;
                if y > 0.5 {
                    shifted += 1;
                }
            }
        }
        (moves, shifted)
    }

    let mut scratch = GlyphScratch::new();

    // Case 1: 11-level DAG (2,048 leaves) shares the 1,000,000-instruction budget.
    // Each leaf spends 20,005 steps (SLOOP 20000 + ALIGNRP + SVTCA[Y] + PUSHB + SHPIX):
    // 49 full leaves execute before the 50th exhausts the shared budget.
    let busy_leaf = [0xB8, 0x4E, 0x20, 0x17, 0x3C, 0x00, 0xB1, 0, 64, 0x38];
    let busy_sfnt = build_dag_font(&busy_leaf, 0, 16);
    assert_eq!(count_moves_and_shifted(&busy_sfnt, &mut scratch), (2048, 49));
    // A subsequent outline call receives a fresh per-glyph budget.
    assert_eq!(count_moves_and_shifted(&busy_sfnt, &mut scratch), (2048, 49));

    // Case 2: large storage buffer charges copy setup cost ((65535 + 4) / 16 = 4096)
    // plus 3 opcodes = 4099 per leaf -> 243 leaves execute instead of 2,048 copies.
    let shift_leaf = [0x00, 0xB1, 0, 64, 0x38];
    let copy_sfnt = build_dag_font(&shift_leaf, u16::MAX, 128);
    assert_eq!(count_moves_and_shifted(&copy_sfnt, &mut scratch), (2048, 243));
}

#[test]
fn def_mindex_and_getvariation_charge_instruction_budget() {
    let mut stack = vec![0i32; 512];
    let mut cvt = [0i32; 4];
    let mut storage = [0i32; 4];
    let mut twilight = make_zone(2);
    let mut glyph = make_zone(2);
    let mut fdefs = vec![FuncDef::default(); 256];
    let mut idefs = vec![FuncDef::default(); 256];

    let mut vm = Vm::new(
        RetainedState::new(HintMode::Vertical, 1 << 16, 16),
        &mut stack,
        &mut cvt,
        &mut storage,
        &mut twilight,
        &mut glyph,
        DefTable::Mut(&mut fdefs),
        DefTable::Mut(&mut idefs),
        &[],
        200,
    );

    // Negative-key FDEF (0x2C) and IDEF (0x89) scan all 256 slots in reverse.
    vm.max_instructions = 100;
    for op in [0x2Cu8, 0x89] {
        let fpgm = [0xB8, 0xFF, 0xFF, op, 0x2D];
        assert_eq!(
            vm.run(ProgramKind::Font, &fpgm, &[], &[], false),
            Err(HintError::InstructionBudgetExceeded)
        );
    }

    // Direct-index FDEF still succeeds within a tight budget (PUSHB + FDEF + ENDF = 3).
    vm.max_instructions = 3;
    assert_eq!(
        vm.run(ProgramKind::Font, &[0xB0, 1, 0x2C, 0x2D], &[], &[], false),
        Ok(())
    );

    // MINDEX (0x26) charges the number of shifted stack slots.
    let mut mindex_code = vec![0x40, 200];
    mindex_code.resize(2 + 200, 7);
    mindex_code.extend_from_slice(&[0xB0, 200, 0x26]);
    vm.max_instructions = 100;
    assert_eq!(
        vm.run(ProgramKind::Glyph, &[], &[], &mindex_code, false),
        Err(HintError::InstructionBudgetExceeded)
    );
    vm.max_instructions = 250;
    assert_eq!(
        vm.run(ProgramKind::Glyph, &[], &[], &mindex_code, false),
        Ok(())
    );

    // GETVARIATION (0x91) charges axis_count (200) before pushing coordinates.
    vm.max_instructions = 100;
    assert_eq!(
        vm.run(ProgramKind::Glyph, &[], &[], &[0x91], false),
        Err(HintError::InstructionBudgetExceeded)
    );
    vm.max_instructions = 200;
    assert_eq!(
        vm.run(ProgramKind::Glyph, &[], &[], &[0x91], false),
        Ok(())
    );
}
