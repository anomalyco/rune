//! Opt-in GPU pass times: `LightRenderer::set_timing` and `LightRenderer::read_timings`.

#![forbid(unsafe_code)]

use super::*;

impl LightRenderer {
    /// Record pass times from the next frame on (off by default): two marker passes and a timestamp resolve per
    /// frame. Needs `Features::TIMESTAMP_QUERY`.
    pub fn set_timing(&mut self, on: bool) {
        *self.timing.get_mut() = on;
    }

    /// Whether frames record pass times.
    pub fn timing(&self) -> bool {
        self.timing.load(Ordering::Relaxed)
    }

    /// Blocking read of the last submitted frame's pass times. Call after the encoder from `render` was submitted.
    /// Turns timing on, so with timing off this returns `None` and the next frame is timed.
    pub fn read_timings(&self, device: &rune_gpu::Device) -> Option<Timings> {
        self.timing.store(true, Ordering::Relaxed);
        if !self.timed {
            return None;
        }
        let (_, _, read) = self.query.as_ref()?;
        let slice = read.slice(..);
        // A map that failed (a lost device) shows as `get_mapped_range`'s error below; a lost or
        // removed device reads as no timings.
        slice.map_async(rune_gpu::MapMode::Read, |_| {});
        rune_staging::health::poll(device, rune_gpu::PollType::wait_indefinitely()).ok()?;
        let mut ticks = [0u64; QUERIES as usize];
        {
            let data = slice.get_mapped_range().ok()?;
            let src: &[u64] = bytemuck::cast_slice(&data);
            if src.len() < QUERIES as usize {
                drop(data);
                read.unmap();
                return None;
            }
            ticks.copy_from_slice(&src[..QUERIES as usize]);
        }
        read.unmap();
        let ms = |a: u32, b: u32| ticks[b as usize].saturating_sub(ticks[a as usize]) as f64 * self.period as f64 / 1e6;
        let gi_ms = |a: u32, b: u32| if self.timed_gi { ms(a, b) } else { 0.0 };
        let (field, shadows, total) = (ms(1, 2), ms(3, 4), ms(0, self.last_query()));
        let gi_scene = gi_ms(5, 6);
        let mut cascades = [0.0; CASCADES as usize];
        for (n, c) in cascades.iter_mut().enumerate() {
            *c = gi_ms(7 + 2 * n as u32, 8 + 2 * n as u32);
        }
        let fluence = gi_ms(7 + 2 * CASCADES, 8 + 2 * CASCADES);
        let gi = gi_scene + cascades.iter().sum::<f64>() + fluence;
        // The surface and composite render passes overlap the compute work on tile GPUs, so they are reported
        // together as the rest of the frame.
        Some(Timings { field, shadows, gi, gi_scene, cascades, fluence, raster: (total - field - shadows - gi).max(0.0), total })
    }

    /// The frame's closing timestamp: after the GI passes, or in the first GI slot when GI didn't run.
    pub(super) fn last_query(&self) -> u32 {
        if self.timed_gi { QUERIES - 1 } else { 5 }
    }

    pub(super) fn queries(device: &rune_gpu::Device) -> (rune_gpu::QuerySet, rune_gpu::Buffer, rune_gpu::Buffer) {
        let qs = device.create_query_set(&rune_gpu::QuerySetDescriptor { label: Some("light ts"), ty: rune_gpu::QueryType::Timestamp, count: QUERIES });
        let resolve = device.create_buffer(&rune_gpu::BufferDescriptor {
            label: Some("light ts resolve"),
            size: QUERIES as u64 * 8,
            usage: rune_gpu::BufferUsages::QUERY_RESOLVE | rune_gpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        });
        let read = device.create_buffer(&rune_gpu::BufferDescriptor {
            label: Some("light ts read"),
            size: QUERIES as u64 * 8,
            usage: rune_gpu::BufferUsages::COPY_DST | rune_gpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        (qs, resolve, read)
    }
}
