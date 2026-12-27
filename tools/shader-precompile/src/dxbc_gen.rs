//! Offline WGSL -> HLSL SM 5.1 -> DXBC archive compiler matching `Dx12PipelineLayout`.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::Path;

use naga::back::hlsl;
use naga::valid::{Capabilities, ValidationFlags, Validator};

use crate::inventory::{Bucket, DxbcLayoutKind, ShaderSpec};
use crate::{blake3, canonical_variant_key, dxbc_fxc, specialize_overrides, write_or_check};

struct CompiledDxbc {
    key: String,
    label: String,
    bytes: Vec<u8>,
}

struct PackedDxbcRow {
    key: String,
    byte_offset: u32,
    byte_len: u32,
}

struct PackedDxbcBucket {
    bytes: Vec<u8>,
    archive_blake3: String,
    rows: Vec<PackedDxbcRow>,
    unique_blobs: usize,
    shader_count: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SlotKind {
    Uniform,
    DynamicUniform,
    Srv,
    Uav,
    Sampler,
    ExternalTexture,
}

/// Inserts the complete runtime pipeline layout entries for `kind`, merged with any additional
/// bindings declared in `module` (for example group 1 in multi-group layer passes).
fn complete_layout_groups(
    module: &naga::Module,
    kind: DxbcLayoutKind,
) -> BTreeMap<u32, BTreeMap<u32, SlotKind>> {
    let mut groups: BTreeMap<u32, BTreeMap<u32, SlotKind>> = BTreeMap::new();

    match kind {
        DxbcLayoutKind::ShaderDeclared => {}
        DxbcLayoutKind::ClassicUber => {
            let g0 = groups.entry(0).or_default();
            g0.insert(0, SlotKind::Uniform); // g: Globals
            g0.insert(1, SlotKind::Srv);     // atlas
            g0.insert(2, SlotKind::Srv);     // images
            g0.insert(3, SlotKind::Uniform); // projection
            g0.insert(4, SlotKind::Sampler); // image_sampler
            g0.insert(6, SlotKind::Srv);     // images_plain
            g0.insert(7, SlotKind::Uniform); // spatial
        }
        DxbcLayoutKind::WindfoilGroup0 => {
            let g0 = groups.entry(0).or_default();
            g0.insert(0, SlotKind::Uniform); // g: Globals
            g0.insert(1, SlotKind::Srv);     // atlas
            g0.insert(2, SlotKind::Srv);     // images
            g0.insert(3, SlotKind::Uniform); // projection
            g0.insert(4, SlotKind::Sampler); // image_sampler
            g0.insert(5, SlotKind::Srv);     // outlines
            g0.insert(6, SlotKind::Srv);     // images_plain
            g0.insert(7, SlotKind::Uniform); // spatial
        }
        DxbcLayoutKind::BackdropBlur => {
            let g0 = groups.entry(0).or_default();
            g0.insert(0, SlotKind::Srv);            // src
            g0.insert(1, SlotKind::Srv);            // extra
            g0.insert(2, SlotKind::Sampler);        // smp
            g0.insert(3, SlotKind::DynamicUniform); // u: Level
        }
        DxbcLayoutKind::FxEffect => {
            let g0 = groups.entry(0).or_default();
            g0.insert(0, SlotKind::Uniform); // Globals
            g0.insert(1, SlotKind::Srv);     // Inst storage (read)
            g0.insert(2, SlotKind::Srv);     // Extra storage (read)
            let g1 = groups.entry(1).or_default();
            g1.insert(0, SlotKind::Srv);     // backdrop
            g1.insert(1, SlotKind::Srv);     // mask / pyramid
            g1.insert(2, SlotKind::Sampler); // sampler
            g1.insert(3, SlotKind::Srv);     // aux tex
            g1.insert(4, SlotKind::Uniform); // backdrop_encoding
        }
    }

    for (_, gv) in module.global_variables.iter() {
        let Some(rb) = gv.binding else { continue };
        let inferred = match &module.types[gv.ty].inner {
            naga::TypeInner::Sampler { .. } => SlotKind::Sampler,
            naga::TypeInner::Image {
                class: naga::ImageClass::External,
                ..
            } => SlotKind::ExternalTexture,
            naga::TypeInner::Image {
                class: naga::ImageClass::Storage { .. },
                ..
            } => SlotKind::Uav,
            naga::TypeInner::Image { .. } => SlotKind::Srv,
            _ => match gv.space {
                naga::AddressSpace::Uniform => SlotKind::Uniform,
                naga::AddressSpace::Storage { access }
                    if access.contains(naga::StorageAccess::STORE) =>
                {
                    SlotKind::Uav
                }
                naga::AddressSpace::Storage { .. } => SlotKind::Srv,
                _ => continue,
            },
        };
        groups.entry(rb.group).or_default().entry(rb.binding).or_insert(inferred);
    }

    groups
}

/// Computes `naga::back::hlsl::Options` using the exact register-cursor ABI of
/// `crates/rune-gpu/src/dx12/pipeline/mod.rs` (`Dx12PipelineLayout`) over the complete runtime
/// pipeline layout for `kind`.
pub(crate) fn build_hlsl_options(module: &naga::Module, kind: DxbcLayoutKind) -> hlsl::Options {
    let mut cbv = (0u8, 0u32);
    let mut srv = (0u8, 0u32);
    let mut uav = (0u8, 0u32);

    let has_immediates = module
        .global_variables
        .iter()
        .any(|(_, gv)| gv.space == naga::AddressSpace::Immediate);
    let immediates_target = if has_immediates {
        let target = hlsl::BindTarget {
            space: cbv.0,
            register: cbv.1,
            ..Default::default()
        };
        cbv.0 += 1;
        cbv.1 += 1;
        Some(target)
    } else {
        None
    };

    let groups = complete_layout_groups(module, kind);
    let mut binding_map = hlsl::BindingMap::new();
    let mut sampler_buffer_binding_map = hlsl::SamplerIndexBufferBindingMap::new();
    let mut external_texture_binding_map = hlsl::ExternalTextureBindingMap::new();

    for (group, entries) in groups {
        let mut sampler_idx = 0u32;
        // 1. Static descriptor-table entries in ascending binding order (matches Dx12PipelineLayout).
        for (&binding, &slot_kind) in &entries {
            let rb = naga::ResourceBinding { group, binding };
            match slot_kind {
                SlotKind::Sampler => {
                    binding_map.insert(
                        rb,
                        hlsl::BindTarget {
                            space: 0,
                            register: sampler_idx,
                            ..Default::default()
                        },
                    );
                    sampler_idx += 1;
                }
                SlotKind::ExternalTexture => {
                    let planes = std::array::from_fn(|_| {
                        let t = hlsl::BindTarget {
                            space: srv.0,
                            register: srv.1,
                            ..Default::default()
                        };
                        srv.1 += 1;
                        t
                    });
                    let params = hlsl::BindTarget {
                        space: cbv.0,
                        register: cbv.1,
                        ..Default::default()
                    };
                    cbv.1 += 1;
                    external_texture_binding_map
                        .insert(rb, hlsl::ExternalTextureBindTarget { planes, params });
                }
                SlotKind::Uniform => {
                    binding_map.insert(
                        rb,
                        hlsl::BindTarget {
                            space: cbv.0,
                            register: cbv.1,
                            ..Default::default()
                        },
                    );
                    cbv.1 += 1;
                }
                SlotKind::Srv => {
                    binding_map.insert(
                        rb,
                        hlsl::BindTarget {
                            space: srv.0,
                            register: srv.1,
                            ..Default::default()
                        },
                    );
                    srv.1 += 1;
                }
                SlotKind::Uav => {
                    binding_map.insert(
                        rb,
                        hlsl::BindTarget {
                            space: uav.0,
                            register: uav.1,
                            ..Default::default()
                        },
                    );
                    uav.1 += 1;
                }
                SlotKind::DynamicUniform => {}
            }
        }
        // 2. Per-group sampler index buffer SRV at end of group's view table.
        if sampler_idx > 0 {
            sampler_buffer_binding_map.insert(
                hlsl::SamplerIndexBufferKey { group },
                hlsl::BindTarget {
                    space: srv.0,
                    register: srv.1,
                    ..Default::default()
                },
            );
            srv.1 += 1;
        }
        // 3. Dynamic uniform root CBVs after the group's view table (matches Dx12PipelineLayout).
        for (&binding, &slot_kind) in &entries {
            if slot_kind == SlotKind::DynamicUniform {
                let rb = naga::ResourceBinding { group, binding };
                binding_map.insert(
                    rb,
                    hlsl::BindTarget {
                        space: cbv.0,
                        register: cbv.1,
                        ..Default::default()
                    },
                );
                cbv.1 += 1;
            }
        }
    }

    let special_constants_binding = Some(hlsl::BindTarget {
        space: cbv.0,
        register: cbv.1,
        ..Default::default()
    });

    hlsl::Options {
        shader_model: hlsl::ShaderModel::V5_1,
        binding_map,
        fake_missing_bindings: true,
        special_constants_binding,
        immediates_target,
        sampler_heap_target: hlsl::SamplerHeapBindTargets {
            standard_samplers: hlsl::BindTarget {
                space: 0,
                register: 0,
                ..Default::default()
            },
            comparison_samplers: hlsl::BindTarget {
                space: 0,
                register: 2048,
                ..Default::default()
            },
        },
        sampler_buffer_binding_map,
        external_texture_binding_map,
        zero_initialize_workgroup_memory: true,
        restrict_indexing: true,
        force_loop_bounding: true,
        ..Default::default()
    }
}

fn stage_profile(stage: naga::ShaderStage) -> Result<&'static str, String> {
    match stage {
        naga::ShaderStage::Vertex => Ok("vs_5_1"),
        naga::ShaderStage::Fragment => Ok("ps_5_1"),
        naga::ShaderStage::Compute => Ok("cs_5_1"),
        other => Err(format!("unsupported shader stage for DXBC SM 5.1: {other:?}")),
    }
}

fn compile_spec_dxbc(spec: &ShaderSpec) -> Result<Vec<CompiledDxbc>, String> {
    let full_hash = blake3::blake3_hex(spec.wgsl.as_bytes());
    let short_hash = &full_hash[..32];

    let mut variant_sets: Vec<Vec<(&'static str, f64)>> =
        Vec::with_capacity(1 + spec.override_variants.len());
    variant_sets.push(Vec::new());
    variant_sets.extend(spec.override_variants.iter().cloned());

    let mut out = Vec::new();
    for constants in variant_sets {
        let base_key = canonical_variant_key(short_hash, &constants);
        let variant_label = if constants.is_empty() {
            spec.label.to_owned()
        } else {
            format!("{} ({constants:?})", spec.label)
        };
        let specialized = specialize_overrides(&spec.wgsl, &constants);
        let module = naga::front::wgsl::parse_str(&specialized).map_err(|e| {
            format!(
                "{variant_label}: WGSL parse failed:\n{}",
                e.emit_to_string(&specialized)
            )
        })?;
        let mut validator = Validator::new(ValidationFlags::all(), Capabilities::all());
        let info = validator
            .validate(&module)
            .map_err(|e| format!("{variant_label}: WGSL validation failed: {e}"))?;

        let hlsl_opts = build_hlsl_options(&module, spec.dxbc_layout);

        for (ep_idx, ep) in module.entry_points.iter().enumerate() {
            let profile = stage_profile(ep.stage)?;
            let pipe_opts = hlsl::PipelineOptions {
                entry_point: Some((ep.stage, ep.name.clone())),
            };
            let mut hlsl_src = String::new();
            let mut writer = hlsl::Writer::new(&mut hlsl_src, &hlsl_opts, &pipe_opts);
            let refl = writer
                .write(&module, &info, None)
                .map_err(|e| format!("{variant_label}::{}: HLSL write failed: {e}", ep.name))?;
            let hlsl_entry = refl
                .entry_point_names
                .get(ep_idx)
                .or_else(|| refl.entry_point_names.first())
                .ok_or_else(|| format!("{variant_label}::{}: missing HLSL reflection name", ep.name))?
                .as_ref()
                .map_err(|e| format!("{variant_label}::{}: HLSL reflection error: {e}", ep.name))?;

            let bytes = dxbc_fxc::compile_hlsl(&variant_label, &hlsl_src, hlsl_entry, profile)?;
            out.push(CompiledDxbc {
                key: format!("{base_key}:{}", ep.name),
                label: format!("{variant_label}::{}", ep.name),
                bytes,
            });
        }
    }
    Ok(out)
}

fn pack_dxbc_bucket(
    shader_count: usize,
    mut entries: Vec<CompiledDxbc>,
) -> Result<PackedDxbcBucket, String> {
    entries.sort_by(|a, b| a.key.cmp(&b.key));
    for pair in entries.windows(2) {
        if pair[0].key == pair[1].key {
            return Err(format!(
                "duplicate DXBC key {} ({} vs {})",
                pair[0].key, pair[0].label, pair[1].label
            ));
        }
    }

    let mut bytes = Vec::new();
    let mut rows = Vec::with_capacity(entries.len());
    let mut dedup: BTreeMap<String, (u32, u32)> = BTreeMap::new();

    for entry in entries {
        let hash = blake3::blake3_hex(&entry.bytes);
        let (byte_offset, byte_len) = if let Some(&span) = dedup.get(&hash) {
            span
        } else {
            let offset = u32::try_from(bytes.len())
                .map_err(|_| "DXBC archive exceeded u32 byte offset".to_owned())?;
            let len = u32::try_from(entry.bytes.len())
                .map_err(|_| "DXBC blob exceeded u32 byte length".to_owned())?;
            bytes.extend_from_slice(&entry.bytes);
            while bytes.len() % 4 != 0 {
                bytes.push(0);
            }
            dedup.insert(hash, (offset, len));
            (offset, len)
        };
        rows.push(PackedDxbcRow {
            key: entry.key,
            byte_offset,
            byte_len,
        });
    }

    let archive_blake3 = blake3::blake3_hex(&bytes);
    Ok(PackedDxbcBucket {
        bytes,
        archive_blake3,
        rows,
        unique_blobs: dedup.len(),
        shader_count,
    })
}

fn format_dxbc_entries(const_name: &str, rows: &[PackedDxbcRow], entry_ty: &str) -> String {
    let mut out = String::new();
    writeln!(out, "#[rustfmt::skip]").ok();
    writeln!(out, "pub(crate) const {const_name}: &[{entry_ty}] = &[").ok();
    for row in rows {
        writeln!(
            out,
            "    {entry_ty} {{ key: {:?}, byte_offset: {}, byte_len: {} }},",
            row.key, row.byte_offset, row.byte_len
        )
        .ok();
    }
    out.push_str("];\n");
    out
}

fn render_gpu_dxbc_table(
    flat: &PackedDxbcBucket,
    uber: &PackedDxbcBucket,
    effects: &PackedDxbcBucket,
) -> String {
    let mut out = format!(
        "// Generated by `tools/shader-precompile --dxbc` (`scripts/precompile-dxbc-shaders.ps1`).\n\
         // Sorted DXBC SM 5.1 lookup tables for `builtin_flat_dx12.dxbc`, `uber_dx12.dxbc`, and `effects_dx12.dxbc`.\n\n\
         use super::BuiltinDxbcEntry;\n\n\
         #[rustfmt::skip]\n\
         #[cfg_attr(not(test), allow(dead_code))]\n\
         pub(crate) const FLAT_ARCHIVE_BLAKE3: &str = {:?};\n\
         #[rustfmt::skip]\n\
         #[cfg_attr(not(test), allow(dead_code))]\n\
         pub(crate) const UBER_ARCHIVE_BLAKE3: &str = {:?};\n\
         #[rustfmt::skip]\n\
         #[cfg_attr(not(test), allow(dead_code))]\n\
         pub(crate) const EFFECTS_ARCHIVE_BLAKE3: &str = {:?};\n\n",
        flat.archive_blake3, uber.archive_blake3, effects.archive_blake3
    );
    out.push_str(&format_dxbc_entries("FLAT_ENTRIES", &flat.rows, "BuiltinDxbcEntry"));
    out.push('\n');
    out.push_str("#[cfg(any(feature = \"uber-shaders\", test))]\n");
    out.push_str(&format_dxbc_entries("UBER_ENTRIES", &uber.rows, "BuiltinDxbcEntry"));
    out.push('\n');
    out.push_str("#[cfg(any(feature = \"effects-shaders\", test))]\n");
    out.push_str(&format_dxbc_entries(
        "EFFECTS_ENTRIES",
        &effects.rows,
        "BuiltinDxbcEntry",
    ));
    out
}

fn render_crate_dxbc_table(label: &str, bucket: &PackedDxbcBucket) -> String {
    let mut out = format!(
        "// Generated by `tools/shader-precompile --dxbc` (`scripts/precompile-dxbc-shaders.ps1`).\n\
         // Sorted DXBC SM 5.1 lookup table for `{label}`.\n\n\
         use rune_gpu::BuiltinDxbcEntry;\n\n\
         #[cfg_attr(not(test), allow(dead_code))]\n\
         #[rustfmt::skip]\n\
         pub(crate) const ARCHIVE_BLAKE3: &str = {:?};\n\n",
        bucket.archive_blake3
    );
    out.push_str(&format_dxbc_entries("ENTRIES", &bucket.rows, "BuiltinDxbcEntry"));
    out
}

pub fn run_dxbc(repo_root: &Path, specs: &[ShaderSpec], check_only: bool) -> Result<(), String> {
    let worker_count = std::thread::available_parallelism()
        .map(|n| n.get().min(8))
        .unwrap_or(4);
    let next_idx = std::sync::atomic::AtomicUsize::new(0);
    let results: std::sync::Mutex<Vec<(Bucket, Result<Vec<CompiledDxbc>, String>)>> =
        std::sync::Mutex::new(Vec::with_capacity(specs.len()));

    std::thread::scope(|s| {
        for _ in 0..worker_count {
            s.spawn(|| loop {
                let i = next_idx.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let Some(spec) = specs.get(i) else { break };
                let res = compile_spec_dxbc(spec);
                results.lock().unwrap().push((spec.bucket, res));
            });
        }
    });

    let mut per_bucket_entries: BTreeMap<Bucket, Vec<CompiledDxbc>> = BTreeMap::new();
    let mut per_bucket_shaders: BTreeMap<Bucket, usize> = BTreeMap::new();
    for bucket in Bucket::ALL {
        per_bucket_entries.insert(bucket, Vec::new());
        per_bucket_shaders.insert(bucket, 0);
    }

    for (bucket, res) in results.into_inner().unwrap() {
        let compiled = res?;
        *per_bucket_shaders.get_mut(&bucket).unwrap() += 1;
        per_bucket_entries.get_mut(&bucket).unwrap().extend(compiled);
    }

    let mut seen_keys: BTreeMap<String, Bucket> = BTreeMap::new();
    for (bucket, entries) in &per_bucket_entries {
        for entry in entries {
            if let Some(prev) = seen_keys.insert(entry.key.clone(), *bucket) {
                return Err(format!(
                    "DXBC key {} appears in both {:?} and {:?}",
                    entry.key, prev, bucket
                ));
            }
        }
    }

    let mut packed: BTreeMap<Bucket, PackedDxbcBucket> = BTreeMap::new();
    for bucket in Bucket::ALL {
        let entries = per_bucket_entries.remove(&bucket).unwrap();
        let shader_count = per_bucket_shaders[&bucket];
        packed.insert(bucket, pack_dxbc_bucket(shader_count, entries)?);
    }

    let mut total_bytes = 0usize;
    let mut total_entries = 0usize;
    let mut total_unique = 0usize;
    for bucket in Bucket::ALL {
        let data = &packed[&bucket];
        let rel = bucket.dxbc_archive_rel_path();
        write_or_check(repo_root, rel, &data.bytes, false, check_only)?;
        total_bytes += data.bytes.len();
        total_entries += data.rows.len();
        total_unique += data.unique_blobs;
        println!(
            "{} {:<52} {:>7} B  ({:>2} shaders, {:>3} entries, {:>3} unique DXBC)",
            if check_only { "ok   " } else { "wrote" },
            rel,
            data.bytes.len(),
            data.shader_count,
            data.rows.len(),
            data.unique_blobs,
        );
    }

    let gpu_table = render_gpu_dxbc_table(&packed[&Bucket::Flat], &packed[&Bucket::Uber], &packed[&Bucket::Effects]);
    write_or_check(
        repo_root,
        "crates/rune-gpu/src/builtin_dxbc/table.rs",
        gpu_table.as_bytes(),
        true,
        check_only,
    )?;

    let crate_tables = [
        (Bucket::Fx, "rune-fx", "crates/rune-fx/src/dxbc_table.rs"),
        (Bucket::Light, "rune-light", "crates/rune-light/src/dxbc_table.rs"),
        (
            Bucket::MediaSurface,
            "rune-media (surface)",
            "crates/rune-media-surface/src/dxbc_table.rs",
        ),
        (
            Bucket::MediaGrade,
            "rune-media (grade)",
            "crates/rune-media-av/src/grade/dxbc_table.rs",
        ),
    ];
    for (bucket, label, rel) in crate_tables {
        let table = render_crate_dxbc_table(label, &packed[&bucket]);
        write_or_check(repo_root, rel, table.as_bytes(), true, check_only)?;
    }

    println!(
        "summary (dxbc): {} shaders, {} stage entries, {} unique DXBC SM 5.1 blobs, {} bytes total",
        specs.len(),
        total_entries,
        total_unique,
        total_bytes,
    );
    Ok(())
}