#![cfg(feature = "tt-hinting")]

mod common;

use common::{Sink, base_tables, build_ivs, build_sfnt, load_repo, pi16, pi32, pu16, pu32};
use rune_font::hint::{
    DefTable, FuncDef, ON_CURVE, ProgramKind, RetainedState, TOUCH_Y, Vm, Zone,
    compute_hinted_scale, div_26dot6, dot14,
    getinfo_bits, mul_26dot6, mul_div, mul_div_no_round, mul14, normalize14,
};
use rune_font::{
    F2Dot14, F26Dot6, FontError, FontRef, Gasp, GlyphId, GlyphScratch, HintError, HintInstance,
    HintMode, HintProgram, Point26, PointI32, RoundMode, RoundState, SFNT_OPENTYPE, SFNT_TRUETYPE,
    gasp_behavior,
    gasp_flags, has_hinting, outline_glyph_hinted, outline_glyph_scaled, tags,
};

fn run_glyph_code(
    mode: HintMode,
    ppem: i32,
    fpgm: &[u8],
    prep: &[u8],
    glyph_code: &[u8],
    cvt: &mut [i32],
    storage: &mut [i32],
    glyph: &mut Zone,
) -> Result<(Vec<i32>, bool), HintError> {
    let mut stack = [0i32; 64];
    let mut twilight = Zone::new();
    let mut fdefs = [FuncDef::default(); 16];
    let mut idefs = [FuncDef::default(); 8];
    let ret = RetainedState::new(mode, 1 << 16, ppem);
    let mut vm = Vm::new(
        ret,
        &mut stack,
        cvt,
        storage,
        &mut twilight,
        glyph,
        DefTable::Mut(&mut fdefs),
        DefTable::Mut(&mut idefs),
        &[],
        0,
    );
    if !fpgm.is_empty() {
        vm.run(ProgramKind::Font, fpgm, prep, glyph_code, false)?;
    }
    if !prep.is_empty() {
        vm.run(ProgramKind::Prep, fpgm, prep, glyph_code, false)?;
    }
    vm.run(ProgramKind::Glyph, fpgm, prep, glyph_code, false)?;
    let out = vm.stack_values().to_vec();
    let bc = vm.graphics.backward_compatibility;
    Ok((out, bc))
}

fn make_zone(pts: &[(i32, i32)]) -> Zone {
    let mut z = Zone::new();
    for &(x, y) in pts {
        let p = Point26::new(F26Dot6(x), F26Dot6(y));
        z.orig.push(p);
        z.cur.push(p);
        z.unscaled.push(PointI32::new(x, y));
        z.tags.push(ON_CURVE);
    }
    if !pts.is_empty() {
        z.contours.push((pts.len() - 1) as u16);
    }
    z
}

#[test]
fn fixed_point_math_and_rounding() {
    assert_eq!(mul_div(100, 64, 50), 128);
    assert_eq!(mul_div(-100, 3, 2), -150);
    assert_eq!(mul_div(3, 1, 2), 2);
    assert_eq!(mul_div_no_round(3, 1, 2), 1);
    assert_eq!(mul_div_no_round(-3, 1, 2), -1);
    assert_eq!(mul_div(i32::MIN, 1, 1), i32::MIN);
    assert_eq!(mul_div_no_round(i32::MIN, 1, 1), i32::MIN);
    assert_eq!(mul_div(10, 20, 0), 0x7FFF_FFFF);

    assert_eq!(mul_26dot6(F26Dot6(96), F26Dot6(128)), F26Dot6(192)); // 1.5 * 2.0 = 3.0
    assert_eq!(div_26dot6(F26Dot6(192), F26Dot6(96)), F26Dot6(128)); // 3.0 / 1.5 = 2.0
    assert_eq!(mul14(64, 0x4000), 64);
    assert_eq!(dot14(64, 128, 0x4000, 0), 64);
    assert_eq!(dot14(64, 128, 0, 0x4000), 128);

    let nx = normalize14(0x4000, 0);
    assert_eq!(nx, PointI32::new(0x4000, 0));
    let ny = normalize14(0, -100);
    assert_eq!(ny, PointI32::new(0, -0x4000));
    let nz = normalize14(0, 0);
    assert_eq!(nz, PointI32::new(0, 0));
    let nd = normalize14(100, 100);
    assert!((nd.x - 11585).abs() <= 2);
    assert!((nd.y - 11585).abs() <= 2);

    let check = |mode: RoundMode, cases: &[(i32, i32)]| {
        let rs = RoundState {
            mode,
            ..RoundState::default()
        };
        for &(inp, exp) in cases {
            assert_eq!(rs.round(F26Dot6(inp)), F26Dot6(exp), "{mode:?}({inp})");
        }
    };
    check(RoundMode::Grid, &[(0, 0), (32, 64), (-32, -64), (50, 64)]);
    check(RoundMode::HalfGrid, &[(0, 32), (32, 32), (-32, -32), (64, 96)]);
    check(RoundMode::DoubleGrid, &[(0, 0), (16, 32), (32, 32), (50, 64)]);
    check(RoundMode::DownToGrid, &[(0, 0), (32, 0), (-32, 0), (64, 64)]);
    check(RoundMode::UpToGrid, &[(0, 0), (1, 64), (-1, -64), (64, 64)]);
    check(RoundMode::Off, &[(0, 0), (17, 17), (-19, -19)]);

    // SROUND: period = 1px (0x40), phase = 0.5px (0x20), threshold = 0/8 (0x04)
    let mut sr = RoundState::default();
    sr.set_super(0x40 | 0x20 | 0x04, false);
    assert_eq!(sr.mode, RoundMode::Super);
    assert_eq!(sr.period, 64);
    assert_eq!(sr.phase, 32);
    assert_eq!(sr.threshold, 0);
    assert_eq!(sr.round(F26Dot6(64)), F26Dot6(32));

    // S45ROUND: period = sqrt(2)/2 px (0x2D41 >> 8 = 45)
    let mut sr45 = RoundState::default();
    sr45.set_super(0x40 | 0x08, true);
    assert_eq!(sr45.mode, RoundMode::Super45);
    assert_eq!(sr45.period, 45);
    assert_eq!(sr45.round(F26Dot6(45)), F26Dot6(45));
}

#[test]
fn gasp_table_parsing() {
    let mut raw = Vec::new();
    pu16(&mut raw, 1); // version 1
    pu16(&mut raw, 3); // numRanges
    pu16(&mut raw, 8);
    pu16(&mut raw, gasp_flags::DOGRAY | gasp_flags::SYMMETRIC_SMOOTHING);
    pu16(&mut raw, 16);
    pu16(
        &mut raw,
        gasp_flags::GRIDFIT | gasp_flags::DOGRAY | gasp_flags::SYMMETRIC_GRIDFIT,
    );
    pu16(&mut raw, 0xFFFF);
    pu16(
        &mut raw,
        gasp_flags::GRIDFIT
            | gasp_flags::DOGRAY
            | gasp_flags::SYMMETRIC_GRIDFIT
            | gasp_flags::SYMMETRIC_SMOOTHING,
    );

    let gasp = Gasp::parse(&raw).unwrap();
    assert_eq!(gasp.version(), 1);
    assert_eq!(gasp.len(), 3);
    assert!(!gasp.is_empty());
    assert_eq!(gasp.behavior(6), gasp_flags::DOGRAY | gasp_flags::SYMMETRIC_SMOOTHING);
    assert_eq!(gasp.behavior(8), gasp_flags::DOGRAY | gasp_flags::SYMMETRIC_SMOOTHING);
    assert_eq!(
        gasp.behavior(12),
        gasp_flags::GRIDFIT | gasp_flags::DOGRAY | gasp_flags::SYMMETRIC_GRIDFIT
    );
    assert_eq!(gasp.behavior(48), 0x000F);

    let mut bad_ver = Vec::new();
    pu16(&mut bad_ver, 2);
    pu16(&mut bad_ver, 0);
    assert_eq!(Gasp::parse(&bad_ver).unwrap_err(), FontError::UnsupportedFormat);
    assert_eq!(Gasp::parse(&[0, 1]).unwrap_err(), FontError::InvalidTable(tags::GASP));

    let mut tables = base_tables(1, &[], &[500]);
    tables.push((tags::GASP, raw));
    let sfnt = build_sfnt(SFNT_TRUETYPE, tables);
    let font = FontRef::from_data(&sfnt).unwrap();
    assert_eq!(gasp_behavior(&font, 8), 0x000A);
    assert_eq!(gasp_behavior(&font, 16), 0x0007);
    assert_eq!(gasp_behavior(&font, 32), 0x000F);
}

#[test]
fn vm_arithmetic_stack_control_flow_and_calls() {
    let mut cvt = [100, 200, 300, 400];
    let mut storage = [0i32; 4];
    let mut glyph = make_zone(&[(0, 0)]);

    // PUSHB[10, 20], ADD -> 30; PUSHB[5], SUB -> 25; DUP, SWAP, ROLL, CINDEX, MINDEX
    // PUSHW[192, 96], DIV -> 128 (3.0 / 1.5 = 2.0); PUSHW[96], MUL -> 192
    let code = [
        0xB1, 10, 20, // PUSHB[2] 10 20
        0x60, // ADD -> 30
        0xB0, 5, // PUSHB[1] 5
        0x61, // SUB -> 25
        0xB9, 0x00, 192, 0x00, 96, // PUSHW[2] 192 96
        0x62, // DIV -> 128
        0xB8, 0x00, 96, // PUSHW[1] 96
        0x63, // MUL -> 192
        // Store 192 at storage[2], read back
        0xB0, 2, 0x23, 0x42, // PUSHB 2, SWAP, WS
        0xB0, 2, 0x43, // PUSHB 2, RS -> 192
        // Stack: [25, 192]; IF (25 < 192) -> push 7 ELSE push 9 EIF
        0xB0, 2, 0x25, // CINDEX(2) -> 25
        0xB0, 2, 0x25, // CINDEX(2) -> 192
        0x50, // LT -> 1
        0x58, // IF
        0xB0, 7, // PUSHB 7
        0x1B, // ELSE
        0xB0, 9, // PUSHB 9
        0x59, // EIF
    ];
    let (st, _) = run_glyph_code(
        HintMode::Vertical,
        16,
        &[],
        &[],
        &code,
        &mut cvt,
        &mut storage,
        &mut glyph,
    )
    .unwrap();
    assert_eq!(st, vec![25, 192, 7]);
    assert_eq!(storage[2], 192);

    // FDEF 0: ADD; CALL 0; LOOPCALL 0 x 3; IDEF 0x95: PUSHB 42
    let fpgm = [
        0xB0, 0, 0x2C, 0x60, 0x2D, // FDEF 0 { ADD } ENDF
        0xB0, 0x95, 0x89, 0xB0, 42, 0x2D, // IDEF 0x95 { PUSHB 42 } ENDF
    ];
    let call_code = [
        0xB3, 1, 2, 3, 4, // PUSHB[4] 1 2 3 4
        0xB1, 3, 0, 0x2A, // PUSHB 3, PUSHB 0, LOOPCALL -> 1+2+3+4 = 10
        0xB0, 5, 0xB0, 0, 0x2B, // PUSHB 5, CALL 0 -> 15
        0x95, // custom IDEF -> pushes 42
        0x60, // ADD -> 57
    ];
    let (st, _) = run_glyph_code(
        HintMode::Vertical,
        16,
        &fpgm,
        &[],
        &call_code,
        &mut cvt,
        &mut storage,
        &mut glyph,
    )
    .unwrap();
    assert_eq!(st, vec![57]);

    // JMPR forward skip over PUSHB 99
    let jmp_code = [0xB0, 3, 0x1C, 0xB0, 99, 0xB0, 11];
    let (st, _) = run_glyph_code(
        HintMode::Vertical,
        16,
        &[],
        &[],
        &jmp_code,
        &mut cvt,
        &mut storage,
        &mut glyph,
    )
    .unwrap();
    assert_eq!(st, vec![11]);
}

#[test]
fn vm_getinfo_v40_flags() {
    use getinfo_bits::*;
    let selector = SEL_VERSION
        | SEL_CLEARTYPE
        | SEL_SUBPIXEL_POS
        | SEL_SYMMETRIC
        | SEL_GRAYSCALE_CLEARTYPE;
    let hi = (selector >> 8) as u8;
    let lo = (selector & 0xFF) as u8;
    let code = [0xB8, hi, lo, 0x88]; // PUSHW selector, GETINFO

    let mut cvt = [];
    let mut storage = [];
    let mut glyph = make_zone(&[(0, 0)]);

    let (vert, bc_v) = run_glyph_code(
        HintMode::Vertical,
        16,
        &[],
        &[],
        &code,
        &mut cvt,
        &mut storage,
        &mut glyph,
    )
    .unwrap();
    assert!(bc_v);
    assert_eq!(
        vert,
        vec![VERSION | RES_CLEARTYPE | RES_SUBPIXEL_POS | RES_SYMMETRIC | RES_GRAYSCALE_CLEARTYPE]
    );

    let (lcd, bc_l) = run_glyph_code(
        HintMode::SmoothLcd,
        16,
        &[],
        &[],
        &code,
        &mut cvt,
        &mut storage,
        &mut glyph,
    )
    .unwrap();
    assert!(bc_l);
    assert_eq!(
        lcd,
        vec![VERSION | RES_CLEARTYPE | RES_SUBPIXEL_POS | RES_SYMMETRIC]
    );

    let (mono, bc_m) = run_glyph_code(
        HintMode::Mono,
        16,
        &[],
        &[],
        &code,
        &mut cvt,
        &mut storage,
        &mut glyph,
    )
    .unwrap();
    assert!(!bc_m);
    assert_eq!(mono, vec![VERSION]);
}

#[test]
fn vm_iup_shpix_and_deltap_v40_backcompat() {
    // 3-point contour: (0, 0), (100, 64), (200, 128)
    // In Vertical mode: move p0.x via SHPIX -> suppressed; move p0.y -> applied;
    // IUP[Y] interpolates p1.y; IUP[X] + post-IUP DELTAP1 -> suppressed!
    let mut glyph = make_zone(&[(10, 0), (100, 64), (200, 128)]);
    glyph.tags[0] |= TOUCH_Y;
    glyph.tags[2] |= TOUCH_Y;
    // ppem = 16, delta_base = 9 -> relative ppem = 7 (0x70); step = +1 px with delta_shift=3 ->
    // arg = 0x70 | 15 = 0x7F => step = (15-8)+1 = +8, << 3 = +64 (1.0 px).
    let code = [
        0x01, // SVTCA[X]
        0xB1, 0, 64, 0x38, // SHPIX p0 by +64 along X (suppressed in v40 Vertical!)
        0x00, // SVTCA[Y]
        0xB1, 0, 64, 0x38, // SHPIX p0 by +64 along Y (allowed: p0 touched Y, pre-IUP)
        0x30, // IUP[Y]: p0 moved 0->64, p2 stayed 128 -> p1 interpolates to 96
        0x31, // IUP[X]: both IUP axes now done
        0xB2, 0x7F, 0, 1, 0x5D, // DELTAP1 (arg=0x7F, p=0, n=1) -> suppressed post-IUP!
    ];
    let mut cvt = [];
    let mut storage = [];
    run_glyph_code(
        HintMode::Vertical,
        16,
        &[],
        &[],
        &code,
        &mut cvt,
        &mut storage,
        &mut glyph,
    )
    .unwrap();
    assert_eq!(glyph.cur[0].x, F26Dot6(10));
    assert_eq!(glyph.cur[0].y, F26Dot6(64));
    assert_eq!(glyph.cur[1].y, F26Dot6(96));
    assert_eq!(glyph.cur[2].y, F26Dot6(128));

    // In Mono mode, both X SHPIX and post-IUP DELTAP1 apply.
    let mut mono = make_zone(&[(10, 0), (100, 64), (200, 128)]);
    mono.tags[0] |= TOUCH_Y;
    mono.tags[2] |= TOUCH_Y;
    run_glyph_code(
        HintMode::Mono,
        16,
        &[],
        &[],
        &code,
        &mut cvt,
        &mut storage,
        &mut mono,
    )
    .unwrap();
    assert_eq!(mono.cur[0].x, F26Dot6(74));
    assert_eq!(mono.cur[0].y, F26Dot6(128));
    assert_eq!(mono.cur[1].y, F26Dot6(96));
}

#[test]
fn vm_rejects_infinite_loops_and_out_of_bounds() {
    let mut cvt = [0i32; 2];
    let mut storage = [0i32; 2];
    let mut glyph = make_zone(&[(0, 0), (64, 64)]);

    // Infinite backward jump: PUSHW -3 (3 bytes), JMPR (at pc=3 -> jumps to pc=0).
    let inf = [0xB8, 0xFF, 0xFD, 0x1C];
    assert_eq!(
        run_glyph_code(
            HintMode::Vertical,
            16,
            &[],
            &[],
            &inf,
            &mut cvt,
            &mut storage,
            &mut glyph,
        )
        .unwrap_err(),
        HintError::InstructionBudgetExceeded
    );

    // Out-of-bounds CVT read/write.
    assert_eq!(
        run_glyph_code(
            HintMode::Vertical,
            16,
            &[],
            &[],
            &[0xB0, 5, 0x45],
            &mut cvt,
            &mut storage,
            &mut glyph,
        )
        .unwrap_err(),
        HintError::InvalidCvtIndex(5)
    );
    assert_eq!(
        run_glyph_code(
            HintMode::Vertical,
            16,
            &[],
            &[],
            &[0xB1, 9, 42, 0x44],
            &mut cvt,
            &mut storage,
            &mut glyph,
        )
        .unwrap_err(),
        HintError::InvalidCvtIndex(9)
    );

    // Out-of-bounds storage read/write.
    assert_eq!(
        run_glyph_code(
            HintMode::Vertical,
            16,
            &[],
            &[],
            &[0xB0, 4, 0x43],
            &mut cvt,
            &mut storage,
            &mut glyph,
        )
        .unwrap_err(),
        HintError::InvalidStorageIndex(4)
    );
    assert_eq!(
        run_glyph_code(
            HintMode::Vertical,
            16,
            &[],
            &[],
            &[0xB1, 7, 1, 0x42],
            &mut cvt,
            &mut storage,
            &mut glyph,
        )
        .unwrap_err(),
        HintError::InvalidStorageIndex(7)
    );

    // Out-of-bounds point access (MDAP[0] 9).
    assert_eq!(
        run_glyph_code(
            HintMode::Vertical,
            16,
            &[],
            &[],
            &[0xB0, 9, 0x2E],
            &mut cvt,
            &mut storage,
            &mut glyph,
        )
        .unwrap_err(),
        HintError::InvalidPointIndex(9)
    );

    // FDEF disallowed in glyph program.
    assert_eq!(
        run_glyph_code(
            HintMode::Vertical,
            16,
            &[],
            &[],
            &[0xB0, 0, 0x2C, 0x2D],
            &mut cvt,
            &mut storage,
            &mut glyph,
        )
        .unwrap_err(),
        HintError::DefinitionInGlyphProgram
    );

    // Infinite recursion caught by call stack depth cap (64).
    let rec_fpgm = [0xB0, 0, 0x2C, 0xB0, 0, 0x2B, 0x2D];
    assert_eq!(
        run_glyph_code(
            HintMode::Vertical,
            16,
            &rec_fpgm,
            &[],
            &[0xB0, 0, 0x2B],
            &mut cvt,
            &mut storage,
            &mut glyph,
        )
        .unwrap_err(),
        HintError::CallStackOverflow
    );

    // Divide by zero.
    assert_eq!(
        run_glyph_code(
            HintMode::Vertical,
            16,
            &[],
            &[],
            &[0xB1, 64, 0, 0x62],
            &mut cvt,
            &mut storage,
            &mut glyph,
        )
        .unwrap_err(),
        HintError::DivideByZero
    );
}

#[test]
fn bundled_inter_and_ibm_plex_mono_hint_cleanly() {
    for (rel, expected_fdefs, expected_gasp_16) in [
        ("crates/rune-text-fonts/assets/Inter-Regular.ttf", 140usize, 0x000Fu16),
        ("crates/rune-text-fonts/assets/IBMPlexMono-Regular.ttf", 10usize, 0x0007u16),
    ] {
        let data = load_repo(rel);
        let font = FontRef::from_data(&data).unwrap();
        assert!(has_hinting(&font), "{rel}");
        assert!(font.has_hinting(), "{rel}");
        assert_eq!(gasp_behavior(&font, 16), expected_gasp_16, "{rel}");

        let prog = HintProgram::parse(&font).unwrap();
        assert!(prog.has_hinting(), "{rel}");
        assert!(prog.cvt_len() > 0, "{rel}");

        assert_eq!(
            HintInstance::new(&font, 0.0, &[], HintMode::Vertical).unwrap_err(),
            HintError::InvalidPpem
        );
        assert_eq!(
            HintInstance::new(&font, f32::NAN, &[], HintMode::Vertical).unwrap_err(),
            HintError::InvalidPpem
        );

        let cmap = font.cmap().unwrap();
        let mut scratch = GlyphScratch::new();
        for mode in [HintMode::None, HintMode::Vertical, HintMode::SmoothLcd, HintMode::Mono] {
            let inst = HintInstance::new(&font, 16.0, &[], mode).unwrap();
            if mode != HintMode::None {
                assert_eq!(inst.function_count(), expected_fdefs, "{rel} {mode:?}");
                assert!(inst.is_enabled(), "{rel} {mode:?}");
            }
            for ch in "Heg0123456789@#&\u{00C0}\u{00E9}\u{00F1} ".chars() {
                let Some(gid) = cmap.map(ch) else {
                    continue;
                };
                let mut sink = Sink::default();
                let metrics = outline_glyph_hinted(&font, &inst, gid, &mut scratch, &mut sink)
                    .unwrap_or_else(|e| panic!("{rel} {mode:?} '{ch}' ({gid:?}): {e}"));
                assert!(metrics.advance_width.is_finite(), "{rel} {mode:?} '{ch}'");
                if ch != ' ' {
                    assert!(!sink.cmds.is_empty(), "{rel} {mode:?} '{ch}'");
                }
            }
        }

        // Verify HintMode::None matches outline_glyph_scaled for 'H'.
        let gid_h = cmap.map('H').unwrap();
        let inst_none = HintInstance::new(&font, 16.0, &[], HintMode::None).unwrap();
        let mut s_hint = Sink::default();
        let mut s_scaled = Sink::default();
        outline_glyph_hinted(&font, &inst_none, gid_h, &mut scratch, &mut s_hint).unwrap();
        let scale = 16.0 / font.head().unwrap().units_per_em as f32;
        outline_glyph_scaled(&font, gid_h, &[], scale, &mut scratch, &mut s_scaled).unwrap();
        assert_eq!(s_hint.cmds, s_scaled.cmds, "{rel} HintMode::None parity");
    }

    // Exercise IBMPlexMono at 8px where `prep` sets `INSTCTRL` bit 0 to disable glyph hinting.
    let ibm_data = load_repo("crates/rune-text-fonts/assets/IBMPlexMono-Regular.ttf");
    let ibm = FontRef::from_data(&ibm_data).unwrap();
    let inst_8 = HintInstance::new(&ibm, 8.0, &[], HintMode::Vertical).unwrap();
    assert!(!inst_8.is_enabled());
    let mut scratch = GlyphScratch::new();
    let mut sink = Sink::default();
    outline_glyph_hinted(&ibm, &inst_8, GlyphId(1), &mut scratch, &mut sink).unwrap();

    // Exercise a variable font (`InterVariable.ttf`) with non-zero coords.
    let iv_data = load_repo("themes/opencode/assets/fonts/InterVariable.ttf");
    let iv = FontRef::from_data(&iv_data).unwrap();
    let coords = [F2Dot14::from_f32(0.5)];
    let inst_iv = HintInstance::new(&iv, 16.0, &coords, HintMode::Vertical).unwrap();
    let gid_a = iv.cmap().unwrap().map('A').unwrap();
    let mut sink_iv = Sink::default();
    let m_iv = outline_glyph_hinted(&iv, &inst_iv, gid_a, &mut scratch, &mut sink_iv).unwrap();
    assert!(m_iv.advance_width > 0.0);
    assert!(!sink_iv.cmds.is_empty());

    // Minimal unhinted TrueType font without fpgm/prep/cvt reports has_hinting() == false.
    let mut tables = base_tables(1, &[], &[500]);
    let mut loca = Vec::new();
    pu32(&mut loca, 0);
    pu32(&mut loca, 0);
    let mut glyf = Vec::new();
    pi16(&mut glyf, 0);
    tables.push((tags::LOCA, loca));
    tables.push((tags::GLYF, glyf));
    let unhinted_sfnt = build_sfnt(SFNT_TRUETYPE, tables);
    let unhinted = FontRef::from_data(&unhinted_sfnt).unwrap();
    assert!(!has_hinting(&unhinted));
    assert_eq!(gasp_behavior(&unhinted, 16), 0);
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
    // (0, 0), (100, 0), (50, 100) all on-curve.
    g.extend_from_slice(&[0x31, 0x33, 0x27, 100, 50, 100]);
    while g.len() % 4 != 0 {
        g.push(0);
    }
    g
}

fn build_maxp_v1(num_glyphs: u16, max_ins: u16, max_stack: u16) -> Vec<u8> {
    let mut m = Vec::new();
    pu32(&mut m, 0x0001_0000);
    pu16(&mut m, num_glyphs);
    for v in [3u16, 1, 0, 0, 2, 0, 0, 0, 0, max_stack, max_ins, 0, 0] {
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

fn build_var_gvar_1glyph(pp1_dx: i16) -> Vec<u8> {
    let mut gdata = Vec::new();
    pu16(&mut gdata, 1); // tupleVariationCount = 1 (all points)
    pu16(&mut gdata, 10); // dataOffset
    pu16(&mut gdata, 6); // variationDataSize
    pu16(&mut gdata, 0x8000); // EMBEDDED_PEAK_TUPLE
    pi16(&mut gdata, 0x4000); // peak = 1.0
    // 7 X deltas: 4 zeros, pp1_dx (word), 2 zeros; 7 Y deltas: 7 zeros.
    gdata.push(0x83);
    gdata.push(0x40);
    pi16(&mut gdata, pp1_dx);
    gdata.push(0x81);
    gdata.push(0x86);
    let mut gvar = Vec::new();
    pu16(&mut gvar, 1); // major
    pu16(&mut gvar, 0); // minor
    pu16(&mut gvar, 1); // axisCount
    pu16(&mut gvar, 0); // sharedTupleCount
    pu32(&mut gvar, 0); // sharedTuplesOffset
    pu16(&mut gvar, 1); // glyphCount
    pu16(&mut gvar, 1); // flags: long offsets
    pu32(&mut gvar, 28); // glyphVariationDataArrayOffset
    pu32(&mut gvar, 0);
    pu32(&mut gvar, gdata.len() as u32);
    gvar.extend_from_slice(&gdata);
    gvar
}

#[test]
fn linear_advance_at_fractional_ppem_for_ibm_plex_mono() {
    let data = load_repo("crates/rune-text-fonts/assets/IBMPlexMono-Regular.ttf");
    let font = FontRef::from_data(&data).unwrap();
    let gid_h = font.cmap().unwrap().map('H').unwrap();
    let mut scratch = GlyphScratch::new();

    // IBMPlexMono has upem=1000, advance=600, and FORCE_INTEGER_PPEM: at 16.5 ppem, linear
    // advance is 600 * 16.5 / 1000 = 9.9 px (whereas rounded-ppem phantom distance differs).
    for mode in [HintMode::Vertical, HintMode::SmoothLcd] {
        let inst = HintInstance::new(&font, 16.5, &[], mode).unwrap();
        let mut sink = Sink::default();
        let metrics = outline_glyph_hinted(&font, &inst, gid_h, &mut scratch, &mut sink).unwrap();
        assert!(
            (metrics.advance_width - 9.9).abs() < 0.001,
            "{mode:?} advance = {}",
            metrics.advance_width
        );
    }

    let inst_mono = HintInstance::new(&font, 16.5, &[], HintMode::Mono).unwrap();
    let mut sink_mono = Sink::default();
    let m_mono = outline_glyph_hinted(&font, &inst_mono, gid_h, &mut scratch, &mut sink_mono).unwrap();
    assert!((m_mono.advance_width - 9.9).abs() > 0.05);
}

#[test]
fn skipped_instructions_count_toward_budget_and_stack_resets() {
    let mut stack = [0i32; 16];
    let mut cvt = [];
    let mut storage = [];
    let mut twilight = Zone::new();
    let mut glyph = make_zone(&[(0, 0)]);
    let mut fdefs = [FuncDef::default(); 4];
    let mut idefs = [FuncDef::default(); 2];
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
        0,
    );

    // Stack must reset to empty between Vm::run calls.
    vm.run(ProgramKind::Glyph, &[], &[], &[0xB0, 99], false).unwrap();
    assert_eq!(vm.stack_values(), &[99]);
    vm.run(ProgramKind::Glyph, &[], &[], &[], false).unwrap();
    assert!(vm.stack_values().is_empty());

    // Large skipped IF branch must exhaust max_instructions.
    let mut big_if = vec![0xB0, 0, 0x58];
    big_if.resize(big_if.len() + 20, 0x7F);
    big_if.push(0x59);
    vm.max_instructions = 8;
    assert_eq!(
        vm.run(ProgramKind::Glyph, &[], &[], &big_if, false).unwrap_err(),
        HintError::InstructionBudgetExceeded
    );

    // Large skipped FDEF body must also exhaust max_instructions.
    let mut big_fdef = vec![0xB0, 0, 0x2C];
    big_fdef.resize(big_fdef.len() + 20, 0x7F);
    big_fdef.push(0x2D);
    assert_eq!(
        vm.run(ProgramKind::Font, &big_fdef, &[], &[], false).unwrap_err(),
        HintError::InstructionBudgetExceeded
    );
}

#[test]
fn non_pedantic_glyph_error_retains_outline_while_prep_propagates() {
    let bad_ins = [0xB1, 64, 0, 0x62]; // 64 / 0 -> DivideByZero
    let glyf = build_triangle_glyph(&bad_ins);
    let mut loca = Vec::new();
    pu16(&mut loca, 0);
    pu16(&mut loca, (glyf.len() / 2) as u16);

    let mut tables = base_tables(1, &[], &[600]);
    tables.retain(|(t, _)| *t != tags::MAXP);
    tables.push((tags::MAXP, build_maxp_v1(1, bad_ins.len() as u16, 16)));
    tables.push((tags::LOCA, loca.clone()));
    tables.push((tags::GLYF, glyf.clone()));
    let sfnt = build_sfnt(SFNT_TRUETYPE, tables);
    let font = FontRef::from_data(&sfnt).unwrap();
    let inst = HintInstance::new(&font, 16.0, &[], HintMode::Vertical).unwrap();
    let mut scratch = GlyphScratch::new();
    let mut sink = Sink::default();
    outline_glyph_hinted(&font, &inst, GlyphId(0), &mut scratch, &mut sink).unwrap();
    assert!(!sink.cmds.is_empty());

    // The same failing bytecode in `prep` must still propagate an error.
    let mut tables_prep = base_tables(1, &[], &[600]);
    tables_prep.retain(|(t, _)| *t != tags::MAXP);
    tables_prep.push((tags::MAXP, build_maxp_v1(1, bad_ins.len() as u16, 16)));
    tables_prep.push((tags::PREP, bad_ins.to_vec()));
    tables_prep.push((tags::LOCA, loca));
    tables_prep.push((tags::GLYF, glyf));
    let sfnt_prep = build_sfnt(SFNT_TRUETYPE, tables_prep);
    let font_prep = FontRef::from_data(&sfnt_prep).unwrap();
    assert_eq!(
        HintInstance::new(&font_prep, 16.0, &[], HintMode::Vertical).unwrap_err(),
        HintError::DivideByZero
    );
}

#[test]
fn hvar_metrics_do_not_double_apply_gvar_phantom_deltas() {
    let glyf = build_triangle_glyph(&[]);
    let mut loca = Vec::new();
    pu16(&mut loca, 0);
    pu16(&mut loca, (glyf.len() / 2) as u16);
    let mut hvar = Vec::new();
    pu16(&mut hvar, 1);
    pu16(&mut hvar, 0);
    pu32(&mut hvar, 20); // ivs offset
    pu32(&mut hvar, 0);
    pu32(&mut hvar, 0);
    pu32(&mut hvar, 0);
    hvar.extend_from_slice(&build_ivs(&[128], &[(0, 0)]));

    let mut tables = base_tables(1, &[], &[640]);
    tables[0].1[18..20].copy_from_slice(&1024u16.to_be_bytes());
    tables.retain(|(t, _)| *t != tags::MAXP);
    tables.push((tags::MAXP, build_maxp_v1(1, 0, 16)));
    tables[3].1[2..4].copy_from_slice(&0i16.to_be_bytes()); // lsb = 0
    tables.push((tags::LOCA, loca));
    tables.push((tags::GLYF, glyf));
    tables.push((tags::FVAR, build_fvar_1axis()));
    tables.push((tags::GVAR, build_var_gvar_1glyph(512)));
    tables.push((tags::HVAR, hvar));
    let sfnt_with = build_sfnt(SFNT_TRUETYPE, tables.clone());
    let font_with = FontRef::from_data(&sfnt_with).unwrap();
    let coords = [F2Dot14::ONE];
    let mut scratch = GlyphScratch::new();
    for mode in [HintMode::Vertical, HintMode::Mono] {
        let inst = HintInstance::new(&font_with, 16.0, &coords, mode).unwrap();
        let mut sink = Sink::default();
        let m = outline_glyph_hinted(&font_with, &inst, GlyphId(0), &mut scratch, &mut sink).unwrap();
        assert!((m.advance_width - 12.0).abs() < 0.001, "{mode:?} got {}", m.advance_width);
    }

    // Without HVAR, gvar pp1 delta (+512) applies: (640 + 512) * 16 / 1024 = 18.0 px.
    tables.retain(|(t, _)| *t != tags::HVAR);
    let sfnt_no = build_sfnt(SFNT_TRUETYPE, tables);
    let font_no = FontRef::from_data(&sfnt_no).unwrap();
    let inst_no = HintInstance::new(&font_no, 16.0, &coords, HintMode::Vertical).unwrap();
    let mut sink_no = Sink::default();
    let m_no = outline_glyph_hinted(&font_no, &inst_no, GlyphId(0), &mut scratch, &mut sink_no).unwrap();
    assert!((m_no.advance_width - 18.0).abs() < 0.001, "got {}", m_no.advance_width);
}

#[test]
fn cvar_deltas_scale_overflow_and_cff_is_enabled() {
    // 16.16 scale overflow check.
    assert!(compute_hinted_scale(100_000.0, 16, 0).is_none());
    assert!(compute_hinted_scale(16.0, 1024, 0).is_some());

    // CFF/OTTO face (no `glyf`) must report `is_enabled() == false`.
    let otto_sfnt = build_sfnt(SFNT_OPENTYPE, base_tables(1, &[], &[500]));
    let otto = FontRef::from_data(&otto_sfnt).unwrap();
    let otto_inst = HintInstance::new(&otto, 16.0, &[], HintMode::Vertical).unwrap();
    assert!(!otto_inst.is_enabled());

    // `cvar` variation delta (+64 on CVT[0] at peak 1.0) applied before scaling.
    let mut cvt = Vec::new();
    pi16(&mut cvt, 64);
    pi16(&mut cvt, 128);
    let mut cvar = Vec::new();
    pu16(&mut cvar, 1); // major
    pu16(&mut cvar, 0); // minor
    pu16(&mut cvar, 1); // tupleVariationCount
    pu16(&mut cvar, 14); // dataOffset
    pu16(&mut cvar, 5); // variationDataSize
    pu16(&mut cvar, 0xA000); // EMBEDDED_PEAK_TUPLE | PRIVATE_POINT_NUMBERS
    pi16(&mut cvar, 0x4000); // peak = 1.0
    cvar.extend_from_slice(&[0x01, 0x00, 0x00, 0x00, 0x40]); // point [0], delta [+64]

    let mut tables = base_tables(1, &[], &[500]);
    tables[0].1[18..20].copy_from_slice(&1024u16.to_be_bytes());
    tables.retain(|(t, _)| *t != tags::MAXP);
    tables.push((tags::MAXP, build_maxp_v1(1, 0, 16)));
    tables.push((tags::LOCA, vec![0u8; 4]));
    tables.push((tags::GLYF, Vec::new()));
    tables.push((tags::FVAR, build_fvar_1axis()));
    tables.push((tags::CVT, cvt));
    tables.push((tags::CVAR, cvar));
    let sfnt = build_sfnt(SFNT_TRUETYPE, tables);
    let font = FontRef::from_data(&sfnt).unwrap();

    let i0 = HintInstance::new(&font, 16.0, &[], HintMode::Vertical).unwrap();
    assert_eq!(i0.cvt(), &[64, 128]);
    let i_half = HintInstance::new(&font, 16.0, &[F2Dot14::from_f32(0.5)], HintMode::Vertical).unwrap();
    assert_eq!(i_half.cvt(), &[96, 128]);
    let i1 = HintInstance::new(&font, 16.0, &[F2Dot14::ONE], HintMode::Vertical).unwrap();
    assert_eq!(i1.cvt(), &[128, 128]);

    // Scale overflow rejected in HintInstance::new.
    let mut small_tables = base_tables(1, &[], &[500]);
    small_tables[0].1[18..20].copy_from_slice(&16u16.to_be_bytes());
    small_tables.push((tags::LOCA, vec![0u8; 4]));
    small_tables.push((tags::GLYF, Vec::new()));
    let small_sfnt = build_sfnt(SFNT_TRUETYPE, small_tables);
    let small = FontRef::from_data(&small_sfnt).unwrap();
    assert_eq!(
        HintInstance::new(&small, 100_000.0, &[], HintMode::Vertical).unwrap_err(),
        HintError::InvalidPpem
    );
}
