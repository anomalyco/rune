//! Independent layered layout for subgraphs that declare their own `direction`.
//!
//! Each eligible subgraph (non-empty, direction differs from its enclosing scope, and no member
//! links outside the subgraph) is laid out on its own with its own streaming memory key, then
//! placed in its enclosing scope as a single rectangular proxy node of its padded box size.
//! Once the root scope is placed, each child scope's [`Placed`] coordinates are shifted onto its
//! proxy box and all frames, edges, and real nodes are drawn into one [`Canvas`] with their
//! original indices intact.

use crate::compat::{Align, Color};

use super::connector::{self, label_box, title_box};
use super::draw::{
    CROSSING_CLUSTER_THRESHOLD, ClusterChains, ClusterSpec, CrossingsIndex, Dir, Edge, Line,
    NodeShape, Parts, TITLE_INSET, draw_node, outline_with_radius, title_x,
};
use super::layered::{GCluster, GEdge, Graph, Placed, layout_keyed};
use super::route::Ctx;
use crate::canvas::parts::{Kind, Part};
use crate::canvas::{Canvas, Measured, over_color, rounded_rect};

#[derive(Clone, Copy)]
enum LocalNode {
    Real(usize),
    Proxy,
}

struct Scope {
    across: bool,
    flip: bool,
    placed: Placed,
    box_origin: [f32; 2],
    box_size: [f32; 2],
    local_nodes: Vec<LocalNode>,
    local_clusters: Vec<usize>,
    local_specs: Vec<ClusterSpec>,
    sizes: Vec<[f32; 2]>,
    shapes: Vec<NodeShape>,
    node_cluster: Vec<Option<usize>>,
    edges: Vec<Edge>,
    labels: Vec<Option<Measured>>,
    orig_edges: Vec<(usize, usize, usize)>,
}

/// Returns `None` when no subgraph needs its own isolated layout (so the caller runs the standard
/// single-graph path unchanged), or `Some(canvas)` when at least one subgraph is isolated.
pub(super) fn try_draw(root_dir: Dir, p: &Parts<'_>, turned: bool) -> Option<Option<Canvas>> {
    let clusters = p.clusters;
    let nodes = p.nodes;
    let edges = p.edges;
    let nc = clusters.len();
    let chains = ClusterChains::build(clusters);

    let mut has_member = vec![false; nc];
    for n in nodes {
        if let Some(c) = n.cluster() {
            for &anc in chains.of(c) {
                has_member[anc] = true;
            }
        }
    }

    // An endpoint is strictly inside `g` when it attaches to a member node of `g` or to a strict
    // descendant subgraph of `g`. Edges stopping on `g`'s own border (or an ancestor's border) do
    // not count as a member linking outside `g`.
    let strict_in = |node: usize, on_c: Option<usize>, g: usize| match on_c {
        Some(c) => c != g && chains.of(c).contains(&g),
        None => nodes[node].cluster().is_some_and(|c| chains.of(c).contains(&g)),
    };

    let mut order: Vec<usize> = (0..nc).collect();
    crate::sort::small_sort_unstable_by(&mut order, |&a, &b| {
        chains.depth(a).cmp(&chains.depth(b)).then_with(|| a.cmp(&b)).is_lt()
    });

    let mut isolated = vec![false; nc];
    let mut eff_dir = vec![root_dir; nc];
    let mut any_isolated = false;
    for &g in &order {
        let depth = chains.depth(g);
        let enclosing = clusters[g]
            .parent
            .filter(|&par| chains.depth(par) < depth)
            .map_or(root_dir, |par| eff_dir[par]);
        let leaks = || {
            edges.iter().any(|e| {
                strict_in(e.from, e.on_cluster[0], g) != strict_in(e.to, e.on_cluster[1], g)
            })
        };
        if has_member[g]
            && depth <= nc
            && let Some(d) = clusters[g].dir
            && d != enclosing
            && !leaks()
        {
            isolated[g] = true;
            eff_dir[g] = d;
            any_isolated = true;
        } else {
            eff_dir[g] = enclosing;
        }
    }
    if !any_isolated {
        return None;
    }

    Some(draw_isolated(root_dir, p, turned, &chains, &order, &isolated, &eff_dir))
}

fn draw_isolated(
    root_dir: Dir,
    p: &Parts<'_>,
    turned: bool,
    chains: &ClusterChains,
    order: &[usize],
    isolated: &[bool],
    eff_dir: &[Dir],
) -> Option<Canvas> {
    let Parts {
        nodes,
        ids,
        edges,
        clusters,
        labels,
        titles,
        edge_font,
        title_font,
        spacing,
        paint,
        hover,
        rect_radius,
    } = *p;
    let nc = clusters.len();

    let nearest_iso = |c: Option<usize>| -> Option<usize> {
        let c = c?;
        chains.of(c).iter().rev().copied().find(|&anc| isolated[anc])
    };
    let node_scope: Vec<Option<usize>> = nodes.iter().map(|n| nearest_iso(n.cluster())).collect();
    let end_scope = |node: usize, on_c: Option<usize>| match on_c {
        Some(c) => nearest_iso(clusters[c].parent),
        None => node_scope[node],
    };

    // Outermost-to-innermost scope list: index 0 is the root diagram.
    let mut scope_roots: Vec<Option<usize>> = Vec::with_capacity(1 + nc);
    scope_roots.push(None);
    let mut scope_of_cluster = vec![usize::MAX; nc];
    for &g in order {
        if isolated[g] {
            scope_of_cluster[g] = scope_roots.len();
            scope_roots.push(Some(g));
        }
    }

    let mut scopes: Vec<Option<Scope>> = (0..scope_roots.len()).map(|_| None).collect();
    let mut proxy_in_parent = vec![(0usize, 0usize); nc];
    let mut cluster_owner = vec![(0usize, 0usize); nc];
    let mut cluster_map = vec![usize::MAX; nc];
    let mut node_map = vec![usize::MAX; nodes.len()];
    let mut proxy_map = vec![usize::MAX; nc];
    let named = !ids.is_empty();

    // Lay out bottom-up so every isolated child's padded box size is known to its parent.
    for si in (0..scope_roots.len()).rev() {
        let root = scope_roots[si];
        let dir = root.map_or(root_dir, |g| eff_dir[g]);
        let across = matches!(dir, Dir::Right | Dir::Left);
        let flip = matches!(dir, Dir::Up | Dir::Left);
        let ax = |s: [f32; 2]| if across { [s[1], s[0]] } else { s };
        let pt = |q: [f32; 2]| if across { [q[1], q[0]] } else { q };

        cluster_map.fill(usize::MAX);
        node_map.fill(usize::MAX);
        proxy_map.fill(usize::MAX);

        let mut local_clusters = Vec::new();
        if let Some(g) = root {
            cluster_map[g] = 0;
            cluster_owner[g] = (si, 0);
            local_clusters.push(g);
        }
        for (c, &is_iso) in isolated.iter().enumerate() {
            if !is_iso && nearest_iso(Some(c)) == root {
                let lci = local_clusters.len();
                cluster_map[c] = lci;
                cluster_owner[c] = (si, lci);
                local_clusters.push(c);
            }
        }

        let mut local_specs = Vec::with_capacity(local_clusters.len());
        let mut g_clusters = Vec::with_capacity(local_clusters.len());
        for &c in &local_clusters {
            let local_parent = if Some(c) == root {
                None
            } else {
                clusters[c]
                    .parent
                    .and_then(|par| (cluster_map[par] != usize::MAX).then_some(cluster_map[par]))
            };
            local_specs.push(ClusterSpec {
                title: String::new(),
                parent: local_parent,
                dir: None,
            });
            let t = &titles[c];
            let lead = if t.text.is_empty() { 0.0 } else { t.size[1] + TITLE_INSET[1] };
            let min_w = if t.text.is_empty() { 0.0 } else { t.size[0] + 2.0 * TITLE_INSET[0] };
            g_clusters.push(GCluster {
                parent: local_parent,
                lead: if across { [lead, 0.0] } else { [0.0, lead] },
                min_span: if across { [0.0, min_w] } else { [min_w, 0.0] },
            });
        }

        let mut local_nodes = Vec::new();
        let mut sizes = Vec::new();
        let mut shapes = Vec::new();
        let mut node_cluster = Vec::new();
        let mut local_ids = Vec::new();

        for (v, n) in nodes.iter().enumerate() {
            if node_scope[v] != root {
                continue;
            }
            node_map[v] = local_nodes.len();
            local_nodes.push(LocalNode::Real(v));
            sizes.push(n.size());
            shapes.push(n.shape());
            node_cluster.push(
                n.cluster()
                    .and_then(|c| (cluster_map[c] != usize::MAX).then_some(cluster_map[c])),
            );
            if named {
                local_ids.push(ids.get(v).cloned().unwrap_or_else(|| format!("#{v}")));
            }
        }
        for (h, &is_iso) in isolated.iter().enumerate() {
            if !is_iso || nearest_iso(clusters[h].parent) != root {
                continue;
            }
            let child = scopes[scope_of_cluster[h]].as_ref()?;
            let li = local_nodes.len();
            proxy_map[h] = li;
            proxy_in_parent[h] = (si, li);
            local_nodes.push(LocalNode::Proxy);
            sizes.push(child.box_size);
            shapes.push(NodeShape::Rect);
            node_cluster.push(
                clusters[h]
                    .parent
                    .and_then(|c| (cluster_map[c] != usize::MAX).then_some(cluster_map[c])),
            );
            if named {
                local_ids.push(format!("\x01g:{h}"));
            }
        }

        let map_end = |node: usize, on_c: Option<usize>| -> Option<(usize, Option<usize>)> {
            if let Some(c) = on_c {
                if isolated[c] {
                    let pr = proxy_map[c];
                    return (pr != usize::MAX).then_some((pr, None));
                }
                let lc = cluster_map[c];
                let local_on = (lc != usize::MAX).then_some(lc);
                if node_map[node] != usize::MAX {
                    return Some((node_map[node], local_on));
                }
                let home = nodes[node].cluster()?;
                let h = chains
                    .of(home)
                    .iter()
                    .copied()
                    .find(|&anc| isolated[anc] && proxy_map[anc] != usize::MAX)?;
                return Some((proxy_map[h], local_on));
            }
            let ln = node_map[node];
            (ln != usize::MAX).then_some((ln, None))
        };

        let mut local_edges = Vec::new();
        let mut local_labels = Vec::new();
        let mut orig_edges = Vec::new();
        let mut g_edges = Vec::new();
        for (ei, e) in edges.iter().enumerate() {
            let s0 = end_scope(e.from, e.on_cluster[0]);
            if s0 != root {
                continue;
            }
            debug_assert_eq!(s0, end_scope(e.to, e.on_cluster[1]));
            let (from, on_from) = map_end(e.from, e.on_cluster[0])?;
            let (to, on_to) = map_end(e.to, e.on_cluster[1])?;
            let (gf, gt) = if flip { (to, from) } else { (from, to) };
            let g_on = if flip {
                [on_to.is_some(), on_from.is_some()]
            } else {
                [on_from.is_some(), on_to.is_some()]
            };
            g_edges.push(GEdge {
                from: gf,
                to: gt,
                label: labels[ei].as_ref().map(|m| ax(label_box(m))),
                minlen: e.minlen,
                invisible: e.line == Line::Invisible,
                on_cluster: g_on,
            });
            local_edges.push(Edge {
                from,
                to,
                label: e.label.clone(),
                line: e.line,
                start: e.start,
                end: e.end,
                minlen: e.minlen,
                style: e.style,
                on_cluster: [on_from, on_to],
            });
            local_labels.push(labels[ei].clone());
            orig_edges.push((ei, e.from, e.to));
        }

        let graph = Graph {
            sizes: sizes.iter().map(|&s| ax(s)).collect(),
            edges: g_edges,
            node_cluster: node_cluster.clone(),
            clusters: g_clusters,
            ids: local_ids,
            across,
            flip,
            turned: root.is_none() && turned,
        };
        let key = root.map(|g| format!("g:{g}:{}:{}", dir_tag(dir), u8::from(turned)));
        let placed = layout_keyed(&graph, spacing, key.as_deref())?;

        let (box_origin, box_size) = if root.is_some() {
            let b = placed.clusters[0];
            if b == [0.0; 4] {
                return None;
            }
            let (p0, p1) = (pt([b[0], b[1]]), pt([b[2], b[3]]));
            (p0, [(p1[0] - p0[0]).max(1.0), (p1[1] - p0[1]).max(1.0)])
        } else {
            ([0.0; 2], [0.0; 2])
        };

        scopes[si] = Some(Scope {
            across,
            flip,
            placed,
            box_origin,
            box_size,
            local_nodes,
            local_clusters,
            local_specs,
            sizes,
            shapes,
            node_cluster,
            edges: local_edges,
            labels: local_labels,
            orig_edges,
        });
    }

    let mut scopes: Vec<Scope> = scopes.into_iter().collect::<Option<Vec<_>>>()?;

    // Shift each child scope top-down onto the proxy box placed in its parent scope.
    for (si, &root) in scope_roots.iter().enumerate().skip(1) {
        let g = root?;
        let (parent_si, proxy_li) = proxy_in_parent[g];
        let ctr = {
            let parent = &scopes[parent_si];
            let raw = parent.placed.centers[proxy_li];
            if parent.across { [raw[1], raw[0]] } else { raw }
        };
        let child = &mut scopes[si];
        let dx = (ctr[0] - child.box_size[0] / 2.0) - child.box_origin[0];
        let dy = (ctr[1] - child.box_size[1] / 2.0) - child.box_origin[1];
        shift_placed(&mut child.placed, if child.across { [dy, dx] } else { [dx, dy] });
    }

    let mut c = Canvas { hover, ..Canvas::default() };
    let cluster_border = crate::canvas::group_border(paint);
    let mut crossing_indices: Vec<CrossingsIndex<'_>> = scopes
        .iter()
        .map(|s| {
            let titled = s
                .local_clusters
                .iter()
                .enumerate()
                .filter(|&(lci, &ci)| {
                    s.placed.clusters[lci] != [0.0; 4] && !titles[ci].text.is_empty()
                })
                .take(CROSSING_CLUSTER_THRESHOLD + 1)
                .count();
            CrossingsIndex::new(&s.placed.paths, s.across, titled > CROSSING_CLUSTER_THRESHOLD)
        })
        .collect();
    let mut scope_titles: Vec<Vec<[f32; 4]>> = vec![Vec::new(); scopes.len()];
    let mut xs = Vec::new();
    for &ci in order {
        let (si, lci) = cluster_owner[ci];
        let s = &scopes[si];
        let b = s.placed.clusters[lci];
        if b == [0.0; 4] {
            continue;
        }
        let (p0, p1) = if s.across {
            ([b[1], b[0]], [b[3], b[2]])
        } else {
            ([b[0], b[1]], [b[2], b[3]])
        };
        c.part(Some(Part::Index(Kind::Frame, ci)));
        c.shape(
            rounded_rect(p0[0], p0[1], p1[0], p1[1], 6.0),
            paint.cluster_fill,
            cluster_border,
            1.0,
        );
        if !titles[ci].text.is_empty() {
            let band = p0[1] + TITLE_INSET[1] + titles[ci].size[1] / 2.0;
            crossing_indices[si].query(band, p0[0], p1[0], &mut xs);
            let at = [title_x(p0[0], p1[0], titles[ci].size[0], &xs), p0[1] + TITLE_INSET[1]];
            c.label_at(
                &titles[ci],
                at,
                title_font,
                paint.text.alpha(paint.text.a * 0.74),
                Align::Start,
            );
            scope_titles[si].push(title_box(&titles[ci], at));
        }
    }

    for (si, s) in scopes.iter().enumerate() {
        if s.edges.is_empty() {
            continue;
        }
        let ax = |sz: [f32; 2]| if s.across { [sz[1], sz[0]] } else { sz };
        let ends = s.edges.iter().map(|e| (e.from, e.to)).collect();
        let boxes = s.labels.iter().map(|l| l.as_ref().map(|m| ax(label_box(m)))).collect();
        let on_cluster: Vec<[Option<usize>; 2]> = s.edges.iter().map(|e| e.on_cluster).collect();
        let local_chains = ClusterChains::build(&s.local_specs);
        let ctx = Ctx::new(
            &s.placed,
            &s.sizes,
            s.shapes.clone(),
            boxes,
            s.across,
            ends,
            rect_radius,
        )
        .titles(scope_titles[si].iter().copied())
        .cluster_ends(&on_cluster)
        .homes(&s.node_cluster, &local_chains)
        .fanned(s.flip);
        let backs: Vec<Color> = s
            .orig_edges
            .iter()
            .map(|&(_, of, ot)| {
                let common =
                    chains.common_depth(clusters, nodes[of].cluster(), nodes[ot].cluster());
                (0..common).fold(paint.surface, |bg, _| over_color(paint.cluster_fill, bg))
            })
            .collect();
        connector::edges_mapped(
            &mut c,
            &ctx,
            &s.edges,
            &s.labels,
            &backs,
            &scope_titles[si],
            s.flip,
            edge_font,
            paint,
            Some(&s.orig_edges),
        );
    }

    let mut global_centers = vec![[0.0f32; 2]; nodes.len()];
    for s in &scopes {
        for (li, &ln) in s.local_nodes.iter().enumerate() {
            if let LocalNode::Real(v) = ln {
                let q = s.placed.centers[li];
                global_centers[v] = if s.across { [q[1], q[0]] } else { q };
            }
        }
    }
    for (i, n) in nodes.iter().enumerate() {
        c.region(i, outline_with_radius(n.shape(), global_centers[i], n.size(), rect_radius));
        c.part(Some(Part::Index(Kind::Node, i)));
        draw_node(&mut c, n, global_centers[i], paint, rect_radius);
    }
    c.part(None);
    Some(c)
}

fn dir_tag(dir: Dir) -> char {
    match dir {
        Dir::Down => 'D',
        Dir::Up => 'U',
        Dir::Right => 'R',
        Dir::Left => 'L',
    }
}

fn shift_placed(placed: &mut Placed, d: [f32; 2]) {
    for p in &mut placed.centers {
        p[0] += d[0];
        p[1] += d[1];
    }
    for path in &mut placed.paths {
        for p in path {
            p[0] += d[0];
            p[1] += d[1];
        }
    }
    for label in placed.labels.iter_mut().flatten() {
        label[0] += d[0];
        label[1] += d[1];
    }
    for b in &mut placed.clusters {
        if *b != [0.0; 4] {
            b[0] += d[0];
            b[1] += d[1];
            b[2] += d[0];
            b[3] += d[1];
        }
    }
}
