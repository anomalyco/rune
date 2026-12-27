use super::*;

fn make_dxbc_with_rdef(
    major: u8,
    minor: u8,
    entries: &[(&[u8], u32, u32, u32, u32)],
) -> Vec<u8> {
    let is_sm51 = major > 5 || (major == 5 && minor >= 1);
    let stride = if is_sm51 { RDEF_BIND_STRIDE_SM51 } else { RDEF_BIND_STRIDE_SM50 };
    let rb_off = RDEF_MIN_LEN;
    let names_base = rb_off + entries.len() * stride;
    let mut names = Vec::new();
    let mut rdef = Vec::new();
    rdef.extend_from_slice(&0u32.to_le_bytes()); // cb_count
    rdef.extend_from_slice(&0u32.to_le_bytes()); // cb_off
    rdef.extend_from_slice(&(entries.len() as u32).to_le_bytes());
    rdef.extend_from_slice(&(rb_off as u32).to_le_bytes());
    rdef.push(minor);
    rdef.push(major);
    rdef.extend_from_slice(&0xffffu16.to_le_bytes()); // pixel shader
    rdef.extend_from_slice(&0u32.to_le_bytes()); // flags
    rdef.extend_from_slice(&0u32.to_le_bytes()); // creator_off
    for &(name, res_type, space, bind_point, bind_count) in entries {
        let name_off = (names_base + names.len()) as u32;
        names.extend_from_slice(name);
        names.push(0);
        rdef.extend_from_slice(&name_off.to_le_bytes());
        rdef.extend_from_slice(&res_type.to_le_bytes());
        rdef.extend_from_slice(&0u32.to_le_bytes()); // return_type
        rdef.extend_from_slice(&1u32.to_le_bytes()); // dimension
        rdef.extend_from_slice(&0u32.to_le_bytes()); // num_samples
        rdef.extend_from_slice(&bind_point.to_le_bytes());
        rdef.extend_from_slice(&bind_count.to_le_bytes());
        rdef.extend_from_slice(&0u32.to_le_bytes()); // flags
        if is_sm51 {
            rdef.extend_from_slice(&space.to_le_bytes());
            rdef.extend_from_slice(&0u32.to_le_bytes()); // id
        }
    }
    rdef.extend_from_slice(&names);

    let chunk_off = (DXBC_MIN_LEN + 4) as u32;
    let total_len = (chunk_off as usize + 8 + rdef.len()) as u32;
    let mut blob = Vec::with_capacity(total_len as usize);
    blob.extend_from_slice(DXBC_MAGIC);
    blob.extend_from_slice(&[0u8; 16]); // digest
    blob.extend_from_slice(&1u32.to_le_bytes()); // version
    blob.extend_from_slice(&total_len.to_le_bytes());
    blob.extend_from_slice(&1u32.to_le_bytes()); // chunk_count
    blob.extend_from_slice(&chunk_off.to_le_bytes());
    blob.extend_from_slice(RDEF_FOURCC);
    blob.extend_from_slice(&(rdef.len() as u32).to_le_bytes());
    blob.extend_from_slice(&rdef);
    blob
}

#[test]
fn rdef_guard_checks_sampler_index_buffers_and_srv_overlaps() {
    let windfoil = make_dxbc_with_rdef(
        5,
        1,
        &[
            (b"images", D3D_SIT_TEXTURE, 0, 1, 1),
            (b"nagaGroup0SamplerIndexArray", D3D_SIT_STRUCTURED, 0, 4, 1),
        ],
    );
    assert!(dxbc_matches_sampler_index_buffers(&windfoil, &[(0, (0, 4))]));
    assert!(!dxbc_matches_sampler_index_buffers(&windfoil, &[(0, (0, 3))]));
    assert!(!dxbc_matches_sampler_index_buffers(&windfoil, &[(0, (1, 4))]));
    assert!(!dxbc_matches_sampler_index_buffers(&windfoil, &[]));

    let wgsl_idx = make_dxbc_with_rdef(5, 1, &[(b"_SamplerIdx_1", D3D_SIT_STRUCTURED, 2, 6, 1)]);
    assert!(dxbc_matches_sampler_index_buffers(&wgsl_idx, &[(0, (0, 3)), (1, (2, 6))]));
    assert!(!dxbc_matches_sampler_index_buffers(&wgsl_idx, &[(0, (0, 3)), (1, (2, 5))]));

    // Regular SRV overlapping the sampler-index slot is rejected; CBV (type 0) is not.
    let srv_overlap = make_dxbc_with_rdef(5, 1, &[(b"tex", D3D_SIT_TEXTURE, 0, 3, 1)]);
    assert!(!dxbc_matches_sampler_index_buffers(&srv_overlap, &[(0, (0, 3))]));
    let cbv_same_reg = make_dxbc_with_rdef(5, 1, &[(b"g", 0, 0, 3, 1)]);
    assert!(dxbc_matches_sampler_index_buffers(&cbv_same_reg, &[(0, (0, 3))]));

    // SM 5.0 (32-byte entries, implicit space 0) and malformed/empty containers.
    let sm50 = make_dxbc_with_rdef(5, 0, &[(b"nagaGroup0SamplerIndexArray", D3D_SIT_STRUCTURED, 9, 3, 1)]);
    assert!(dxbc_matches_sampler_index_buffers(&sm50, &[(0, (0, 3))]));
    assert!(!dxbc_matches_sampler_index_buffers(&sm50, &[(0, (0, 4))]));
    assert!(!dxbc_matches_sampler_index_buffers(&windfoil[..windfoil.len() - 4], &[(0, (0, 4))]));
    assert!(!dxbc_matches_sampler_index_buffers(&windfoil[..16], &[]));

    let mut no_rdef = vec![0u8; DXBC_MIN_LEN];
    no_rdef[..4].copy_from_slice(DXBC_MAGIC);
    assert!(dxbc_matches_sampler_index_buffers(&no_rdef, &[(0, (0, 3))]));

    let dxbc_mod = Dx12ShaderModule::from_dxbc(None, &windfoil).unwrap();
    let bindings = RootSignatureBindings { sampler_index_buffers: vec![(0, (0, 3))], ..Default::default() };
    assert_eq!(dxbc_mod.try_resolve_precompiled("fs", &bindings, &[]), Some(windfoil.as_slice()));
    let wgsl_mod = Dx12ShaderModule::from_wgsl(None, "");
    assert!(matches!(
        wgsl_mod.resolve_bytecode_with_precompiled("fs", ShaderStageKind::Fragment, &bindings, &[], Some(&windfoil), None, &crate::Dx12Compiler::Fxc, false),
        Ok(std::borrow::Cow::Borrowed(b)) if b == windfoil.as_slice(),
    ));
}

#[test]
fn from_wgsl_cow_moves_owned_source_without_cloning() {
    let owned = String::from("@vertex fn vs() -> @builtin(position) vec4<f32> { return vec4<f32>(0.0); }");
    let ptr = owned.as_ptr();
    let len = owned.len();
    let module = Dx12ShaderModule::from_wgsl_cow(Some("owned"), std::borrow::Cow::Owned(owned));
    assert_eq!(module.label.as_deref(), Some("owned"));
    assert!(matches!(
        module.binary,
        Dx12ShaderBinary::Wgsl(ref src) if src.as_ptr() == ptr && src.len() == len
    ));
}

#[test]
fn shader_ref_static_dxbc_borrows_without_cloning_and_preserves_public_layout() {
    static VALID: [u8; DXBC_MIN_LEN] = {
        let mut buf = [0u8; DXBC_MIN_LEN];
        buf[0] = b'D';
        buf[1] = b'X';
        buf[2] = b'B';
        buf[3] = b'C';
        buf
    };
    assert!(validate_dxbc_container(&VALID).is_ok());
    assert!(matches!(validate_dxbc_container(b"DXBC"), Err(ShaderError::InvalidBytecode(_))));
    assert!(matches!(validate_dxbc_container(&[0u8; DXBC_MIN_LEN]), Err(ShaderError::InvalidBytecode(_))));

    let bindings = RootSignatureBindings::default();
    let static_ref = Dx12ShaderRef::StaticDxbc(&VALID);
    let pre = static_ref.try_resolve_precompiled("vs", &bindings, &[]).expect("static pre");
    assert_eq!(pre.as_ptr(), VALID.as_ptr());
    assert_eq!(pre.len(), VALID.len());
    assert!(matches!(
        static_ref.resolve_bytecode("cs", ShaderStageKind::Compute, &bindings, &[], &crate::Dx12Compiler::Fxc, false),
        Ok(std::borrow::Cow::Borrowed(b)) if b.as_ptr() == VALID.as_ptr() && b.len() == VALID.len()
    ));
    assert!(matches!(
        static_ref.resolve_bytecode_with_precompiled("vs", ShaderStageKind::Vertex, &bindings, &[], None, None, &crate::Dx12Compiler::Fxc, true),
        Ok(std::borrow::Cow::Borrowed(b)) if b.as_ptr() == VALID.as_ptr() && b.len() == VALID.len()
    ));

    let owned = Dx12ShaderModule::from_dxbc(Some("owned"), &VALID).expect("owned dxbc");
    assert!(matches!(
        Dx12ShaderRef::Module(&owned).resolve_bytecode("vs", ShaderStageKind::Vertex, &bindings, &[], &crate::Dx12Compiler::Fxc, false),
        Ok(std::borrow::Cow::Borrowed(b)) if b == VALID
    ));

    // Public `Dx12ShaderModule` fields and exhaustive `Dx12ShaderBinary` variants stay unchanged.
    let literal = Dx12ShaderModule {
        label: Some(String::from("lit")),
        binary: Dx12ShaderBinary::Dxbc(Vec::new()),
    };
    let label_ref: Option<&String> = literal.label.as_ref();
    assert_eq!(label_ref.map(String::as_str), Some("lit"));
    match literal.binary {
        Dx12ShaderBinary::Dxbc(v) => assert!(v.is_empty()),
        Dx12ShaderBinary::Dxil(_) | Dx12ShaderBinary::Wgsl(_) => panic!("unexpected variant"),
    }
}

#[test]
fn fxc_compile_flags_skips_optimization_only_on_software_adapters() {
    assert_eq!(fxc_compile_flags(false), D3DCOMPILE_OPTIMIZATION_LEVEL3);
    assert_eq!(fxc_compile_flags(true), D3DCOMPILE_SKIP_OPTIMIZATION);
}

fn make_dxbc_container(chunks: &[(&[u8; 4], &[u8])]) -> Vec<u8> {
    let table_end = DXBC_MIN_LEN + chunks.len() * 4;
    let body_len: usize = chunks.iter().map(|(_, payload)| 8 + payload.len()).sum();
    let total_len = table_end + body_len;
    let mut blob = Vec::with_capacity(total_len);
    blob.extend_from_slice(DXBC_MAGIC);
    blob.extend_from_slice(&[0u8; 16]); // digest
    blob.extend_from_slice(&1u32.to_le_bytes()); // version
    blob.extend_from_slice(&(total_len as u32).to_le_bytes());
    blob.extend_from_slice(&(chunks.len() as u32).to_le_bytes());
    let mut offset = table_end;
    for (_, payload) in chunks {
        blob.extend_from_slice(&(offset as u32).to_le_bytes());
        offset += 8 + payload.len();
    }
    for (fourcc, payload) in chunks {
        blob.extend_from_slice(*fourcc);
        blob.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        blob.extend_from_slice(payload);
    }
    blob
}

#[test]
fn is_dxil_container_accepts_only_well_framed_dxil_without_legacy_dxbc() {
    let dxil = make_dxbc_container(&[(b"ISG1", b"in"), (b"OSG1", b"out"), (b"DXIL", b"bitcode")]);
    assert!(is_dxil_container(&dxil));
    let dxil_with_debug = make_dxbc_container(&[(b"DXIL", b"bitcode"), (b"ILDB", b"dbg")]);
    assert!(is_dxil_container(&dxil_with_debug));

    // Resolved bytes from a `Dx12ShaderBinary::Wgsl` module are classified by container contents.
    let wgsl_mod = Dx12ShaderModule::from_wgsl(None, "");
    let bindings = RootSignatureBindings::default();
    let resolved = wgsl_mod
        .resolve_bytecode_with_precompiled(
            "vs",
            ShaderStageKind::Vertex,
            &bindings,
            &[],
            Some(&dxil),
            None,
            &crate::Dx12Compiler::Auto,
            false,
        )
        .expect("resolved dxil");
    assert!(is_dxil_container(&resolved));

    // Missing/empty DXIL, legacy FXC bytecode, and hybrid containers fail closed.
    assert!(!is_dxil_container(&make_dxbc_container(&[])));
    assert!(!is_dxil_container(&make_dxbc_container(&[(b"RDEF", b"meta")])));
    assert!(!is_dxil_container(&make_dxbc_container(&[(b"ILDB", b"dbg")])));
    assert!(!is_dxil_container(&make_dxbc_container(&[(b"DXIL", b"")])));
    assert!(!is_dxil_container(&make_dxbc_container(&[(b"SHEX", b"sm5")])));
    assert!(!is_dxil_container(&make_dxbc_container(&[(b"SHDR", b"sm4")])));
    assert!(!is_dxil_container(&make_dxbc_container(&[(b"DXIL", b"bc"), (b"SHEX", b"sm5")])));
    assert!(!is_dxil_container(&make_dxbc_container(&[(b"DXIL", b"bc"), (b"SHDR", b"sm4")])));

    // Malformed headers, overlapping offsets, truncations, and integer overflows fail closed.
    assert!(!is_dxil_container(&dxil[..16]));
    assert!(!is_dxil_container(&dxil[..dxil.len() - 1]));
    let mut bad_magic = dxil.clone();
    bad_magic[0] = b'X';
    assert!(!is_dxil_container(&bad_magic));
    let mut huge_count = dxil.clone();
    huge_count[28..32].copy_from_slice(&u32::MAX.to_le_bytes());
    assert!(!is_dxil_container(&huge_count));
    let mut overlap_off = dxil.clone();
    overlap_off[32..36].copy_from_slice(&0u32.to_le_bytes());
    assert!(!is_dxil_container(&overlap_off));
    let mut huge_off = dxil.clone();
    huge_off[32..36].copy_from_slice(&u32::MAX.to_le_bytes());
    assert!(!is_dxil_container(&huge_off));
    let mut huge_len = make_dxbc_container(&[(b"DXIL", b"bc")]);
    let len_off = DXBC_MIN_LEN + 4 + 4;
    huge_len[len_off..len_off + 4].copy_from_slice(&u32::MAX.to_le_bytes());
    assert!(!is_dxil_container(&huge_len));
}
