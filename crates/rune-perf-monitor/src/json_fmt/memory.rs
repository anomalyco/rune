//! Memory, residency and layer-pool sections of the capture JSON.

use std::io::{self, Write};

use rune::render::residency::LayerSurfacePools;

use crate::export::CaptureExport;

use super::prim::{
    ScratchWriter, write_comma_opt_u64, write_f64, write_i128, write_json_str,
    write_signed_us_as_ms,
};
use super::{close_array, kv, write_opt};

pub(super) fn write_memory(out: &mut ScratchWriter<'_>, exp: &CaptureExport) -> io::Result<()> {
    out.write_all(b"{\n    \"status\": ")?;
    write_json_str(out, exp.process_status)?;
    out.write_all(b",\n    \"primary\": ")?;
    write_json_str(out, exp.memory_primary)?;
    out.write_all(b",\n    \"slopeRssBytesPerSec\": ")?;
    write_opt(out, exp.slope_rss_bytes_per_sec, write_f64)?;
    out.write_all(b",\n    \"lastRestReclaim\": ")?;
    write_opt(out, exp.last_rest_reclaim, |o, r| {
        kv(o, b"{ \"atMs\": ", r.at_us_signed, write_signed_us_as_ms)?;
        write!(o, ", \"deltaBytes\": {} }}", r.delta_bytes)
    })?;
    if !exp.memory_breakdown.is_empty() {
        out.write_all(b",\n    \"breakdown\": {")?;
        for (i, &(name, bytes)) in exp.memory_breakdown.iter().enumerate() {
            out.write_all(if i == 0 { b" " } else { b", " })?;
            write_json_str(out, name)?;
            write!(out, ": {bytes}")?;
        }
        out.write_all(b" }")?;
    }
    if let Some(res) = exp.residency {
        write_residency(out, res, exp.layer_pools.as_deref())?;
    }
    if let Some(fp) = exp.macos_footprint.as_deref() {
        write_macos_footprint(out, fp)?;
    }
    out.write_all(
        b",\n    \"cols\": [\"atMs\",\"rss\",\"footprint\",\"commit\",\"heapLive\",\"rssPeak\",\"footprintPeak\",\"anonRss\"],\n    \"rows\": [",
    )?;
    for (i, row) in exp.memory_rows.iter().enumerate() {
        out.write_all(if i == 0 { b"\n      [" } else { b",\n      [" })?;
        write_signed_us_as_ms(out, row.at_us_signed)?;
        for v in [row.rss, row.footprint, row.commit] {
            write_comma_opt_u64(out, v)?;
        }
        out.write_all(b",")?;
        write_opt(out, row.heap_live.map(i128::from), write_i128)?;
        for v in [row.rss_peak, row.footprint_peak, row.anon_rss] {
            write_comma_opt_u64(out, v)?;
        }
        out.write_all(b"]")?;
    }
    close_array(out, exp.memory_rows.is_empty(), b"]\n  }")
}

fn write_owner_residency(
    out: &mut ScratchWriter<'_>,
    r: rune::render::OwnerResidency,
    domain: Option<&'static str>,
) -> io::Result<()> {
    out.write_all(b"{ ")?;
    if let Some(d) = domain {
        kv(out, b"\"domain\": ", d, write_json_str)?;
        out.write_all(b", ")?;
    }
    write!(
        out,
        "\"allocated\": {}, \"used\": {}, \"pinned\": {}, \"evictable\": {}, \"inFlight\": {}, \"allocations\": {} }}",
        r.allocated_bytes,
        r.used_bytes,
        r.pinned_bytes,
        r.evictable_bytes,
        r.in_flight_bytes,
        r.allocations,
    )
}

fn write_residency(
    out: &mut ScratchWriter<'_>,
    res: rune::render::WindowResidency,
    layer_pools: Option<&LayerSurfacePools>,
) -> io::Result<()> {
    write!(
        out,
        ",\n    \"residency\": {{\n      \"deviceEpoch\": {},\n      \"windowId\": {},\n      \"gpuLogical\": ",
        res.device_epoch, res.window_id,
    )?;
    write_owner_residency(out, res.gpu_logical_totals(), None)?;
    out.write_all(b",\n      \"cpuHeap\": ")?;
    write_owner_residency(out, res.cpu_heap_totals(), None)?;
    out.write_all(b",\n      \"owners\": {")?;
    for (i, (owner, r)) in res.iter().enumerate() {
        out.write_all(if i == 0 {
            b"\n        "
        } else {
            b",\n        "
        })?;
        write_json_str(out, owner.as_str())?;
        out.write_all(b": ")?;
        write_owner_residency(out, r, Some(owner.domain().as_str()))?;
    }
    out.write_all(b"\n      }")?;
    if let Some(pools) = layer_pools {
        write_layer_pools(out, pools)?;
    }
    out.write_all(b"\n    }")
}

/// Writes each nonzero `LayerSurfaces` class in canonical slot order. An all-zero breakdown
/// writes `{}`, so a measured zero stays distinct from an absent breakdown.
fn write_layer_pools(out: &mut ScratchWriter<'_>, pools: &LayerSurfacePools) -> io::Result<()> {
    out.write_all(b",\n      \"layerPools\": {")?;
    let mut empty = true;
    for (class, r) in pools
        .iter()
        .filter(|&(_, r)| r != rune::render::OwnerResidency::ZERO)
    {
        out.write_all(if empty { b"\n        " } else { b",\n        " })?;
        empty = false;
        write_json_str(out, class.as_str())?;
        out.write_all(b": ")?;
        write_owner_residency(out, r, None)?;
    }
    out.write_all(if empty { b"}" } else { b"\n      }" })
}

/// Writes the export-time macOS footprint object: authoritative `physFootprintBytes`
/// (`ri_phys_footprint`), explicit VM-walk `complete`/`truncated` flags, libmalloc zone stats
/// (including `mallocReservedSlackBytes`), and `mach_vm_region_recurse` VM-region estimates
/// (not additive ledger shares of `physFootprintBytes`).
fn write_macos_footprint(
    out: &mut ScratchWriter<'_>,
    fp: &procwatch::MacosFootprint,
) -> io::Result<()> {
    out.write_all(b",\n    \"macosFootprint\": { \"physFootprintBytes\": ")?;
    write_opt(out, fp.phys_footprint_bytes, super::prim::write_u64)?;
    write!(
        out,
        ", \"complete\": {}, \"truncated\": {}, \"vmRegionEstimate\": true, \"iosurfaceBytes\": {}, \"iokitMetalBytes\": {}, \"mallocZonesBytes\": {}, \"mallocInUseBytes\": {}, \"mallocAllocatedBytes\": {}, \"mallocReservedSlackBytes\": {}, \"stacksBytes\": {}, \"dyldDataDirtyBytes\": {}, \"mappedFilesBytes\": {}, \"otherAnonBytes\": {}",
        if fp.complete { "true" } else { "false" },
        if fp.truncated { "true" } else { "false" },
        fp.iosurface_bytes,
        fp.iokit_metal_bytes,
        fp.malloc_zones_bytes,
        fp.malloc_in_use_bytes,
        fp.malloc_allocated_bytes,
        fp.malloc_reserved_slack_bytes,
        fp.stacks_bytes,
        fp.dyld_data_dirty_bytes,
        fp.mapped_files_bytes,
        fp.other_anon_bytes,
    )?;
    if let Some(metal_bytes) = fp.metal_driver_allocated_bytes {
        write!(out, ", \"metalDriverAllocatedBytes\": {metal_bytes}")?;
    }
    out.write_all(b" }")
}
