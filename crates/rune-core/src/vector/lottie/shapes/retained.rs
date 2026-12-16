//! Retained CPU byte estimates for lowered Lottie [`VectorNode`] trees (keyframe tracks,
//! gradient stops, path vertices, and stroke dash arrays).

use crate::color::Color;
use crate::fx::FxHashSet;
use crate::shape::Path;
use crate::vector::item::VectorGeometry;
use crate::vector::scene::{MAX_GROUP_DEPTH, VectorNode};
use crate::vector::style::VectorPaint;
use crate::vector::track::{Track, TrackKey};

use super::super::anim::{path_track_vertex_count, path_vertex_count};

#[inline]
fn track_heap_bytes<T>(track: &Track<T>) -> usize {
    if track.as_constant().is_some() {
        0
    } else {
        track.key_count().saturating_sub(1).saturating_mul(std::mem::size_of::<TrackKey<T>>())
    }
}

fn gradient_heap_bytes(track: &Track<crate::shape::Gradient>) -> usize {
    let stop_bytes = |n: usize| {
        if n > 2 { n.saturating_mul(std::mem::size_of::<(f32, Color)>()) } else { 0 }
    };
    if let Some(g) = track.as_constant() {
        return stop_bytes(g.stops().len());
    }
    let stops: usize = track
        .iter_keys()
        .map(|k| stop_bytes(k.value.stops().len()))
        .fold(0usize, usize::saturating_add);
    track_heap_bytes(track).saturating_add(stops)
}

/// Estimates retained CPU bytes across lowered [`VectorNode`] trees, including deep-cloned
/// keyframe tracks, heap-allocated gradient stops, path vertices, deduplicated shared `Area`
/// meshes, and stroke dash arrays.
pub(in crate::vector::lottie) fn estimate_nodes_bytes(
    nodes: &[VectorNode],
    depth: usize,
) -> usize {
    let mut seen_areas = FxHashSet::default();
    estimate_nodes_bytes_inner(nodes, depth, &mut seen_areas)
}

fn estimate_nodes_bytes_inner(
    nodes: &[VectorNode],
    depth: usize,
    seen_areas: &mut FxHashSet<usize>,
) -> usize {
    let mut total = nodes.len().saturating_mul(std::mem::size_of::<VectorNode>());
    if depth >= MAX_GROUP_DEPTH {
        return total;
    }
    for node in nodes {
        match node {
            VectorNode::Group(g) => {
                total = total
                    .saturating_add(g.name.as_ref().map_or(0, String::len))
                    .saturating_add(track_heap_bytes(&g.transform))
                    .saturating_add(track_heap_bytes(&g.opacity));
                if let Some(clip) = &g.clip {
                    total = total
                        .saturating_add(track_heap_bytes(&clip.path))
                        .saturating_add(path_track_vertex_count(&clip.path).saturating_mul(16));
                }
                if let Some(matte) = &g.matte {
                    total = total
                        .saturating_add(track_heap_bytes(&matte.path))
                        .saturating_add(path_track_vertex_count(&matte.path).saturating_mul(16));
                }
                total = total.saturating_add(estimate_nodes_bytes_inner(
                    &g.children,
                    depth + 1,
                    seen_areas,
                ));
            }
            VectorNode::Shape(s) => {
                total = total
                    .saturating_add(s.name.as_ref().map_or(0, String::len))
                    .saturating_add(track_heap_bytes(&s.transform))
                    .saturating_add(track_heap_bytes(&s.opacity));
                match &s.geometry {
                    VectorGeometry::Path(p) => {
                        total = total.saturating_add(path_vertex_count(p).saturating_mul(16));
                    }
                    VectorGeometry::Morph(m) => {
                        total = total
                            .saturating_add(m.vertex_count().saturating_mul(16))
                            .saturating_add(m.key_count().saturating_mul(std::mem::size_of::<TrackKey<Path>>()));
                    }
                    VectorGeometry::Rect { origin, size, radii } => {
                        total = total
                            .saturating_add(track_heap_bytes(origin))
                            .saturating_add(track_heap_bytes(size))
                            .saturating_add(track_heap_bytes(radii));
                    }
                    VectorGeometry::Ellipse { center, radius } => {
                        total = total
                            .saturating_add(track_heap_bytes(center))
                            .saturating_add(track_heap_bytes(radius));
                    }
                    VectorGeometry::Area(a) => {
                        if seen_areas.insert(a.ptr_id()) {
                            total = total.saturating_add(a.retained_bytes());
                        }
                    }
                }
                if let Some(fill) = &s.fill {
                    total = total.saturating_add(track_heap_bytes(&fill.opacity));
                    match &fill.paint {
                        VectorPaint::Solid(t) => {
                            total = total.saturating_add(track_heap_bytes(t));
                        }
                        VectorPaint::Gradient(t) => {
                            total = total.saturating_add(gradient_heap_bytes(t));
                        }
                    }
                }
                if let Some(stroke) = &s.stroke {
                    total = total
                        .saturating_add(stroke.dash_array.len().saturating_mul(std::mem::size_of::<f32>()))
                        .saturating_add(track_heap_bytes(&stroke.color))
                        .saturating_add(track_heap_bytes(&stroke.width))
                        .saturating_add(track_heap_bytes(&stroke.dash_offset))
                        .saturating_add(track_heap_bytes(&stroke.trim_start))
                        .saturating_add(track_heap_bytes(&stroke.trim_end))
                        .saturating_add(track_heap_bytes(&stroke.trim_offset))
                        .saturating_add(track_heap_bytes(&stroke.opacity));
                }
            }
        }
    }
    total
}
