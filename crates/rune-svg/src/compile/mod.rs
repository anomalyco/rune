//! SVG compilation IR (`CompiledSvg`, `DrawCmd`, `IconPlan`) and top-level entry points.

pub mod canvas;
pub(crate) mod defs;
pub(crate) mod elements;
pub(crate) mod image;
pub(crate) mod marker;
pub(crate) mod resources;
pub(crate) mod shapes;
pub(crate) mod style;
pub(crate) mod walk;

use rune_core::HashSet as FxHashSet;

use crate::geom::{Cap, Join, Transform};

use crate::aaa::Rule;
use crate::blit::pixmap::{BlendMode, Pixmap};
use crate::css::Stylesheet;
use crate::limits::{CompileBudget, MAX_SVG_SIDE, SvgError, SvgOptions, decompress_svgz};
use crate::path_stroke::PathBuf;
use crate::xml::{PreserveAspectRatio, ViewBox, XmlDoc, resolve_root_viewport, view_box_transform};

use defs::{DefsTable, GradientDef, MaskType, Units};

/// Compiled paint server ready for rasterization.
#[derive(Clone, Debug)]
pub(crate) enum Paint {
    /// Symbolic `currentColor` resolved at render time via [`RenderOptions::current_color`].
    CurrentColor,
    /// Straight sRGB RGBA8 solid color.
    Solid([u8; 4]),
    /// Linear or radial gradient with resolved stops and units.
    Gradient(GradientDef),
    /// Tiling pattern sub-scene.
    Pattern(Box<PatternPlan>),
}

/// Compiled `<pattern>` definition ready for tile rasterization.
#[derive(Clone, Debug)]
pub(crate) struct PatternPlan {
    /// Tile rect in pattern space `[x, y, w, h]`.
    pub(crate) tile_rect: [f32; 4],
    /// Transform from pattern space to user space (`patternTransform`, plus `objectBoundingBox` if needed).
    pub(crate) pattern_tf: Transform,
    /// Flat draw commands for the pattern tile.
    pub(crate) cmds: Vec<DrawCmd>,
}

/// Fill style on a compiled path.
#[derive(Clone, Debug)]
pub(crate) struct FillStyle {
    pub(crate) paint: Paint,
    pub(crate) opacity: f32,
    pub(crate) rule: Rule,
}

/// Stroke style on a compiled path.
#[derive(Clone, Debug)]
pub(crate) struct StrokeStyle {
    pub(crate) paint: Paint,
    pub(crate) opacity: f32,
    pub(crate) width: f32,
    pub(crate) cap: Cap,
    pub(crate) join: Join,
    pub(crate) miter_limit: f32,
    pub(crate) dasharray: Vec<f32>,
    pub(crate) dashoffset: f32,
    pub(crate) non_scaling: bool,
}

/// One shape inside a `<clipPath>` (optionally intersected with its own nested `clip-path`).
#[derive(Clone, Debug)]
pub(crate) struct ClipShape {
    pub(crate) path: PathBuf,
    pub(crate) ctm: Transform,
    pub(crate) rule: Rule,
    pub(crate) child_clip: Option<Box<ClipPlan>>,
}

/// Compiled `<clipPath>` (potentially chained to an outer `<clipPath>`).
#[derive(Clone, Debug)]
pub(crate) struct ClipPlan {
    pub(crate) shapes: Vec<ClipShape>,
    pub(crate) units: Units,
    pub(crate) clip_tf: Transform,
    pub(crate) owner_ctm: Transform,
    pub(crate) owner_bbox: Option<[f32; 4]>,
    pub(crate) parent_clip: Option<Box<ClipPlan>>,
}

impl Drop for ClipPlan {
    fn drop(&mut self) {
        let mut stack: Vec<Box<ClipPlan>> = Vec::new();
        if let Some(p) = self.parent_clip.take() {
            stack.push(p);
        }
        for sh in &mut self.shapes {
            if let Some(c) = sh.child_clip.take() {
                stack.push(c);
            }
        }
        while let Some(mut plan) = stack.pop() {
            if let Some(p) = plan.parent_clip.take() {
                stack.push(p);
            }
            for sh in &mut plan.shapes {
                if let Some(c) = sh.child_clip.take() {
                    stack.push(c);
                }
            }
        }
    }
}

/// Compiled `<mask>` sub-scene.
#[derive(Clone, Debug)]
pub(crate) struct MaskPlan {
    pub(crate) mask_type: MaskType,
    /// Optional mask clip rect in user space `[x, y, w, h]`.
    pub(crate) rect_user: Option<[f32; 4]>,
    pub(crate) owner_ctm: Transform,
    pub(crate) cmds: Vec<DrawCmd>,
    pub(crate) parent_mask: Option<Box<MaskPlan>>,
}

impl Drop for MaskPlan {
    fn drop(&mut self) {
        let mut cur = self.parent_mask.take();
        while let Some(mut next) = cur {
            cur = next.parent_mask.take();
        }
    }
}

/// Filter color interpolation space.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum ColorInterp {
    #[default]
    LinearRgb,
    SRgb,
}

/// Input buffer selector for filter primitives.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum FilterInput {
    SourceGraphic,
    SourceAlpha,
    Named(Box<str>),
    Previous,
}

/// `feColorMatrix` operation mode.
#[derive(Clone, Debug)]
pub(crate) enum ColorMatrixOp {
    Matrix([f32; 20]),
    Saturate(f32),
    HueRotate(f32),
    LuminanceToAlpha,
}

/// `feComposite` operator.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum CompositeOp {
    Over,
    In,
    Out,
    Atop,
    Xor,
    Lighter,
    Arithmetic { k1: f32, k2: f32, k3: f32, k4: f32 },
}

/// Filter primitive kinds.
#[derive(Clone, Debug)]
pub(crate) enum FilterPrimKind {
    GaussianBlur {
        input: FilterInput,
        std_x: f32,
        std_y: f32,
    },
    DropShadow {
        input: FilterInput,
        dx: f32,
        dy: f32,
        std_x: f32,
        std_y: f32,
        color: [u8; 4],
    },
    Offset {
        input: FilterInput,
        dx: f32,
        dy: f32,
    },
    Flood {
        color: [u8; 4],
    },
    ColorMatrix {
        input: FilterInput,
        op: ColorMatrixOp,
    },
    Blend {
        in1: FilterInput,
        in2: FilterInput,
        mode: BlendMode,
    },
    Composite {
        in1: FilterInput,
        in2: FilterInput,
        op: CompositeOp,
    },
    Merge {
        inputs: Vec<FilterInput>,
    },
    Image {
        pixmap: Option<Pixmap>,
        cmds: Vec<DrawCmd>,
    },
}

/// One primitive inside a [`FilterPlan`].
#[derive(Clone, Debug)]
pub(crate) struct FilterPrim {
    pub(crate) kind: FilterPrimKind,
    pub(crate) result: Option<Box<str>>,
    pub(crate) interp: ColorInterp,
}

/// Compiled `<filter>` graph.
#[derive(Clone, Debug)]
pub(crate) struct FilterPlan {
    /// Filter region in user space `[x0, y0, x1, y1]`.
    pub(crate) region_user: Option<[f32; 4]>,
    pub(crate) owner_ctm: Transform,
    pub(crate) primitive_units: Units,
    pub(crate) owner_bbox: Option<[f32; 4]>,
    pub(crate) prims: Vec<FilterPrim>,
}

/// Flat draw command emitted by the iterative compiler and consumed by the iterative blitter.
#[derive(Clone, Debug)]
pub(crate) enum DrawCmd {
    PushLayer {
        opacity: f32,
        blend_mode: BlendMode,
        /// Optional clip rectangle in user coordinates `[x0, y0, x1, y1]` (e.g. nested `<svg>` overflow).
        rect_clip: Option<([f32; 4], Transform)>,
        clip: Option<Box<ClipPlan>>,
        mask: Option<Box<MaskPlan>>,
        filter: Option<Box<FilterPlan>>,
        /// Cached user-space bounding box of this layer's contents (filled in on `PopLayer`).
        layer_bbox_root: Option<[f32; 4]>,
    },
    PopLayer,
    DrawPath {
        path: PathBuf,
        ctm: Transform,
        fill: Option<FillStyle>,
        stroke: Option<StrokeStyle>,
        stroke_first: bool,
        crisp_edges: bool,
        /// Object bounding box in local path coordinates `[min_x, min_y, max_x, max_y]`.
        object_bbox: [f32; 4],
    },
    DrawImage {
        pixmap: Pixmap,
        /// Destination rect in local coordinates `[x, y, w, h]`.
        dst_rect: [f32; 4],
        ctm: Transform,
        opacity: f32,
        par: PreserveAspectRatio,
    },
}

/// Alias for [`SvgOptions`] when compiling reusable [`SvgDocument`]s.
pub type CompileOptions = SvgOptions;

/// Render-time parameters applied when rasterizing a compiled [`SvgDocument`] / [`CompiledSvg`]
/// without re-parsing XML.
#[derive(Clone, Copy, Debug)]
pub struct RenderOptions {
    /// Target pixel dimensions `[width, height]`. Pass `[0, 0]` for 2x intrinsic size.
    pub target_px: [u32; 2],
    /// Optional root `viewBox` override `[x, y, w, h]` applied at render time.
    pub view_box_override: Option<[f32; 4]>,
    /// Optional `currentColor` override resolved for symbolic `Paint::CurrentColor` paints & stops.
    pub current_color: Option<[u8; 4]>,
    /// Multiplier applied at render time to stroke widths without `vector-effect="non-scaling-stroke"`.
    pub stroke_scale: f32,
}

impl Default for RenderOptions {
    fn default() -> Self {
        Self {
            target_px: [0, 0],
            view_box_override: None,
            current_color: None,
            stroke_scale: 1.0,
        }
    }
}

/// Alias for [`CompiledSvg`] emphasizing parse-once / render-many icon & image reuse.
pub type SvgDocument = CompiledSvg;

/// A compiled SVG document ready for rasterization at any target resolution, theme color, or stroke scale.
#[derive(Clone, Debug)]
pub struct CompiledSvg {
    pub(crate) intrinsic: [f32; 2],
    pub(crate) viewport_size: [f32; 2],
    pub(crate) root_vb_tf: Transform,
    pub(crate) root_view_box: Option<ViewBox>,
    pub(crate) root_par: PreserveAspectRatio,
    pub(crate) default_current_color: [u8; 4],
    pub(crate) default_stroke_scale: f32,
    pub(crate) cmds: Vec<DrawCmd>,
    pub(crate) budget_snapshot: CompileBudget,
}

impl CompiledSvg {
    /// Parses and compiles a full SVG or SVGZ document.
    pub fn parse(bytes: &[u8], opts: &CompileOptions) -> Result<Self, SvgError> {
        compile_svg(bytes, opts)
    }

    /// Parses and compiles a bare SVG inner fragment (such as an icon body `<path .../>`) directly
    /// without wrapping or rewriting XML strings.
    pub fn from_fragment(
        body: &str,
        default_view_box: [f32; 4],
        opts: &CompileOptions,
    ) -> Result<Self, SvgError> {
        if body.len() > opts.budget.max_bytes {
            return Err(SvgError::new("SVG is too large"));
        }
        let [vx, vy, vw, vh] = default_view_box;
        if !vx.is_finite() || !vy.is_finite() || !vw.is_finite() || !vh.is_finite() || vw <= 0.0 || vh <= 0.0 {
            return Err(SvgError::new("invalid icon viewBox"));
        }
        let mut budget = opts.budget.clone();
        let mut doc = XmlDoc::parse_fragment(body, &mut budget)?;
        doc.unwrap_single_svg_root();
        let vb = ViewBox {
            x: vx,
            y: vy,
            w: vw,
            h: vh,
        };
        let par = PreserveAspectRatio::default();
        let root_vb_tf = view_box_transform(vb, 0.0, 0.0, vw, vh, par);
        let sheet = Stylesheet::from_doc(&doc, &mut budget)?;
        let defs = DefsTable::build(&doc);
        let cmds = walk::compile_tree(
            doc,
            sheet,
            defs,
            Transform::IDENTITY,
            [vw, vh],
            opts,
            &mut budget,
        )?;
        Ok(Self {
            intrinsic: [vw, vh],
            viewport_size: [vw, vh],
            root_vb_tf,
            root_view_box: Some(vb),
            root_par: par,
            default_current_color: opts.current_color,
            default_stroke_scale: if opts.stroke_scale.is_finite() && opts.stroke_scale > 0.0 {
                opts.stroke_scale
            } else {
                1.0
            },
            cmds,
            budget_snapshot: budget,
        })
    }

    /// Resolved intrinsic CSS-pixel dimensions `[width, height]`.
    #[inline]
    pub fn intrinsic_size(&self) -> [f32; 2] {
        self.intrinsic
    }

    /// Approximate Rust-heap footprint of this compiled SVG (iteratively accounting for all owned
    /// paths, paint servers, gradient stops, recursive clip/mask chains, filters, and embedded
    /// rasters so bounded multi-size caches cannot undercount).
    pub fn estimated_bytes(&self) -> usize {
        fn path_bytes(path: &PathBuf) -> usize {
            path.verbs
                .capacity()
                .saturating_add(path.points.capacity().saturating_mul(std::mem::size_of::<[f32; 2]>()))
        }
        fn filter_input_bytes(inp: &FilterInput) -> usize {
            match inp {
                FilterInput::Named(s) => s.len(),
                FilterInput::SourceGraphic | FilterInput::SourceAlpha | FilterInput::Previous => 0,
            }
        }
        fn paint_bytes<'a>(
            paint: &'a Paint,
            cmd_stack: &mut Vec<&'a [DrawCmd]>,
            seen_stops: &mut FxHashSet<usize>,
        ) -> usize {
            match paint {
                Paint::CurrentColor | Paint::Solid(_) => 0,
                Paint::Gradient(grad) => {
                    let stops: &[defs::GradientStop] = match grad {
                        defs::GradientDef::Linear(g) => &g.stops,
                        defs::GradientDef::Radial(g) => &g.stops,
                    };
                    if seen_stops.insert(stops.as_ptr().addr()) {
                        stops.len().saturating_mul(std::mem::size_of::<defs::GradientStop>())
                    } else {
                        0
                    }
                }
                Paint::Pattern(pat) => {
                    cmd_stack.push(&pat.cmds);
                    std::mem::size_of::<PatternPlan>()
                        .saturating_add(pat.cmds.capacity().saturating_mul(std::mem::size_of::<DrawCmd>()))
                }
            }
        }
        fn clip_bytes(root: &ClipPlan) -> usize {
            let mut total = 0usize;
            let mut stack: Vec<&ClipPlan> = vec![root];
            while let Some(plan) = stack.pop() {
                total = total
                    .saturating_add(std::mem::size_of::<ClipPlan>())
                    .saturating_add(plan.shapes.capacity().saturating_mul(std::mem::size_of::<ClipShape>()));
                for sh in &plan.shapes {
                    total = total.saturating_add(path_bytes(&sh.path));
                    if let Some(child) = sh.child_clip.as_deref() {
                        stack.push(child);
                    }
                }
                if let Some(parent) = plan.parent_clip.as_deref() {
                    stack.push(parent);
                }
            }
            total
        }
        fn mask_bytes<'a>(root: &'a MaskPlan, cmd_stack: &mut Vec<&'a [DrawCmd]>) -> usize {
            let mut total = 0usize;
            let mut cur = Some(root);
            while let Some(m) = cur {
                total = total
                    .saturating_add(std::mem::size_of::<MaskPlan>())
                    .saturating_add(m.cmds.capacity().saturating_mul(std::mem::size_of::<DrawCmd>()));
                cmd_stack.push(&m.cmds);
                cur = m.parent_mask.as_deref();
            }
            total
        }
        fn filter_bytes<'a>(plan: &'a FilterPlan, cmd_stack: &mut Vec<&'a [DrawCmd]>) -> usize {
            let mut total = std::mem::size_of::<FilterPlan>()
                .saturating_add(plan.prims.capacity().saturating_mul(std::mem::size_of::<FilterPrim>()));
            for prim in &plan.prims {
                if let Some(res) = prim.result.as_deref() {
                    total = total.saturating_add(res.len());
                }
                match &prim.kind {
                    FilterPrimKind::GaussianBlur { input, .. }
                    | FilterPrimKind::DropShadow { input, .. }
                    | FilterPrimKind::Offset { input, .. }
                    | FilterPrimKind::ColorMatrix { input, .. } => {
                        total = total.saturating_add(filter_input_bytes(input));
                    }
                    FilterPrimKind::Blend { in1, in2, .. }
                    | FilterPrimKind::Composite { in1, in2, .. } => {
                        total = total
                            .saturating_add(filter_input_bytes(in1))
                            .saturating_add(filter_input_bytes(in2));
                    }
                    FilterPrimKind::Merge { inputs } => {
                        total = total.saturating_add(
                            inputs.capacity().saturating_mul(std::mem::size_of::<FilterInput>()),
                        );
                        for inp in inputs {
                            total = total.saturating_add(filter_input_bytes(inp));
                        }
                    }
                    FilterPrimKind::Image { pixmap, cmds } => {
                        if let Some(pm) = pixmap {
                            total = total.saturating_add(pm.data().len());
                        }
                        if !cmds.is_empty() {
                            total = total.saturating_add(
                                cmds.capacity().saturating_mul(std::mem::size_of::<DrawCmd>()),
                            );
                            cmd_stack.push(cmds);
                        }
                    }
                    FilterPrimKind::Flood { .. } => {}
                }
            }
            total
        }

        let mut total = std::mem::size_of::<Self>()
            .saturating_add(self.cmds.capacity().saturating_mul(std::mem::size_of::<DrawCmd>()));
        let mut cmd_stack: Vec<&[DrawCmd]> = vec![&self.cmds];
        let mut seen_stops: FxHashSet<usize> = FxHashSet::default();
        while let Some(slice) = cmd_stack.pop() {
            for cmd in slice {
                match cmd {
                    DrawCmd::DrawPath { path, fill, stroke, .. } => {
                        total = total.saturating_add(path_bytes(path));
                        if let Some(f) = fill {
                            total = total.saturating_add(paint_bytes(&f.paint, &mut cmd_stack, &mut seen_stops));
                        }
                        if let Some(s) = stroke {
                            total = total
                                .saturating_add(s.dasharray.capacity().saturating_mul(std::mem::size_of::<f32>()))
                                .saturating_add(paint_bytes(&s.paint, &mut cmd_stack, &mut seen_stops));
                        }
                    }
                    DrawCmd::DrawImage { pixmap, .. } => {
                        total = total.saturating_add(pixmap.data().len());
                    }
                    DrawCmd::PushLayer { clip, mask, filter, .. } => {
                        if let Some(c) = clip.as_deref() {
                            total = total.saturating_add(clip_bytes(c));
                        }
                        if let Some(m) = mask.as_deref() {
                            total = total.saturating_add(mask_bytes(m, &mut cmd_stack));
                        }
                        if let Some(f) = filter.as_deref() {
                            total = total.saturating_add(filter_bytes(f, &mut cmd_stack));
                        }
                    }
                    DrawCmd::PopLayer => {}
                }
            }
        }
        total
    }

    /// Returns `true` if any stroked path in this document has a device-space stroke width
    /// `<= 1.0 + 1.0 / 256.0` pixels at uniform render `scale`.
    pub fn has_hairline(&self, scale: f32) -> bool {
        self.cmds.iter().any(|cmd| {
            if let DrawCmd::DrawPath {
                ctm,
                stroke: Some(st),
                ..
            } = cmd
            {
                let device = if st.non_scaling {
                    st.width
                } else {
                    let det = (ctm.xx * ctm.yy - ctm.xy * ctm.yx).abs().sqrt();
                    st.width * scale * det
                };
                device <= 1.0 + 1.0 / 256.0
            } else {
                false
            }
        })
    }

    /// Rasterizes this compiled document using parameterized [`RenderOptions`] into a premultiplied [`Pixmap`].
    pub fn render(&self, render_opts: &RenderOptions) -> Result<Pixmap, SvgError> {
        let (w, h, root_tf) = self.resolve_render_transform(render_opts)?;
        let mut budget = self.budget_snapshot.clone();
        let effective_color = render_opts.current_color.unwrap_or(self.default_current_color);
        let effective_stroke_scale = if render_opts.stroke_scale.is_finite() && render_opts.stroke_scale > 0.0 {
            render_opts.stroke_scale * self.default_stroke_scale
        } else {
            self.default_stroke_scale
        };
        let vp = render_opts
            .view_box_override
            .map_or(self.viewport_size, |[_, _, vw, vh]| [vw, vh]);
        crate::blit::render_compiled(
            self,
            w,
            h,
            root_tf,
            vp,
            effective_color,
            effective_stroke_scale,
            &mut budget,
        )
    }

    /// Rasterizes this compiled document into straight-alpha sRGB RGBA8 bytes `(w, h, rgba)`.
    pub fn render_rgba(&self, render_opts: &RenderOptions) -> Result<(u32, u32, Vec<u8>), SvgError> {
        let pm = self.render(render_opts)?;
        Ok((pm.width(), pm.height(), pm.into_straight_rgba()))
    }

    fn resolve_render_transform(
        &self,
        render_opts: &RenderOptions,
    ) -> Result<(u32, u32, Transform), SvgError> {
        let [iw, ih] = self.intrinsic;
        let (w, h) = match render_opts.target_px {
            [0, 0] => {
                let (w, h, _) = crate::fitted_svg_dimensions(iw, ih, 0)?;
                (w, h)
            }
            [tw, th] => {
                if tw == 0 || th == 0 || tw > MAX_SVG_SIDE || th > MAX_SVG_SIDE {
                    return Err(SvgError::new("invalid SVG raster size"));
                }
                (tw, th)
            }
        };
        let vb_tf = if let Some([vx, vy, vw, vh]) = render_opts.view_box_override {
            if !vx.is_finite() || !vy.is_finite() || !vw.is_finite() || !vh.is_finite() || vw <= 0.0 || vh <= 0.0 {
                return Err(SvgError::new("invalid viewBox override"));
            }
            view_box_transform(
                ViewBox { x: vx, y: vy, w: vw, h: vh },
                0.0,
                0.0,
                w as f32,
                h as f32,
                self.root_par,
            )
        } else if let Some(vb) = self.root_view_box {
            view_box_transform(vb, 0.0, 0.0, w as f32, h as f32, self.root_par)
        } else {
            if !iw.is_finite() || !ih.is_finite() || iw <= 0.0 || ih <= 0.0 {
                return Err(SvgError::new("SVG has invalid or zero dimensions"));
            }
            let sx = (f64::from(w) / f64::from(iw)) as f32;
            let sy = (f64::from(h) / f64::from(ih)) as f32;
            if !sx.is_finite() || !sy.is_finite() || sx <= 0.0 || sy <= 0.0 {
                return Err(SvgError::new("SVG has invalid or zero dimensions"));
            }
            Transform::new(sx, 0.0, 0.0, sy, 0.0, 0.0)
        };
        Ok((w, h, vb_tf))
    }
}

/// Compiled icon plan ready for direct rasterization with zero XML rewriting.
#[derive(Clone, Debug)]
pub struct IconPlan {
    pub(crate) compiled: CompiledSvg,
    pub(crate) px: u32,
    pub(crate) current_color: [u8; 4],
    pub(crate) stroke_scale: f32,
}

impl IconPlan {
    /// Target square side length in device pixels.
    #[inline]
    pub fn px(&self) -> u32 {
        self.px
    }

    /// Rasterizes this icon plan into straight-alpha sRGB RGBA8 bytes (`px * px * 4`).
    pub fn render_rgba(&self) -> Result<Vec<u8>, SvgError> {
        self.render_rgba_with(self.current_color, self.stroke_scale)
    }

    /// Re-renders this cached icon plan at a different `current_color` and `stroke_scale` with zero re-parsing.
    pub fn render_rgba_with(&self, current_color: [u8; 4], stroke_scale: f32) -> Result<Vec<u8>, SvgError> {
        let (_, _, rgba) = self.compiled.render_rgba(&RenderOptions {
            target_px: [self.px, self.px],
            view_box_override: None,
            current_color: Some(current_color),
            stroke_scale,
        })?;
        Ok(rgba)
    }

    /// Exports this icon plan as flat Canvas 2D draw operations for browser `Path2D` rendering.
    ///
    /// Returns `None` when the icon produces no visible draw ops, uses an unsupported feature, or
    /// exceeds the cumulative expanded gradient-stop export cap.
    pub fn to_canvas_ops(&self) -> Option<canvas::CanvasIconPlan> {
        canvas::build_canvas_icon_plan(self)
    }
}

/// Compiles an SVG or SVGZ document into a flat [`CompiledSvg`] command list.
pub fn compile_svg(bytes: &[u8], options: &SvgOptions) -> Result<CompiledSvg, SvgError> {
    let mut budget = options.budget.clone();
    compile_svg_at_depth(bytes, 0, options, &mut budget)
}

/// Compiles an SVG or SVGZ document at a given sub-SVG nesting depth (`0` = root).
pub(crate) fn compile_svg_at_depth(
    bytes: &[u8],
    sub_depth: usize,
    options: &SvgOptions,
    budget: &mut CompileBudget,
) -> Result<CompiledSvg, SvgError> {
    if bytes.len() > budget.max_bytes {
        return Err(SvgError::new("SVG is too large"));
    }
    let unzipped;
    let raw = if bytes.starts_with(&[0x1f, 0x8b]) {
        unzipped = decompress_svgz(bytes, budget.max_bytes)?;
        unzipped.as_slice()
    } else {
        bytes
    };
    let text = std::str::from_utf8(raw).map_err(|_| SvgError::new("SVG is not UTF-8"))?;
    let doc = XmlDoc::parse(text, budget)?;
    let (intrinsic, vb, par) = resolve_root_viewport(&doc)?;
    let root_vb_tf = match vb {
        Some(v) => view_box_transform(v, 0.0, 0.0, intrinsic[0], intrinsic[1], par),
        None => Transform::IDENTITY,
    };
    let sheet = Stylesheet::from_doc(&doc, budget)?;
    let defs = DefsTable::build(&doc);
    let _ = sub_depth;
    let viewport_size = vb.map_or(intrinsic, |v| [v.w, v.h]);
    let cmds = walk::compile_tree(
        doc,
        sheet,
        defs,
        Transform::IDENTITY,
        viewport_size,
        options,
        budget,
    )?;
    Ok(CompiledSvg {
        intrinsic,
        viewport_size,
        root_vb_tf,
        root_view_box: vb,
        root_par: par,
        default_current_color: options.current_color,
        default_stroke_scale: if options.stroke_scale.is_finite() && options.stroke_scale > 0.0 {
            options.stroke_scale
        } else {
            1.0
        },
        cmds,
        budget_snapshot: budget.clone(),
    })
}

/// Compiles a bare icon SVG body fragment directly (zero XML string rewriting!) into an [`IconPlan`].
pub fn compile_icon_plan(
    body: &str,
    view_box: [f32; 4],
    px: u32,
    current_color: [u8; 4],
    stroke_scale: f32,
) -> Result<IconPlan, SvgError> {
    if px == 0 || px > MAX_SVG_SIDE {
        return Err(SvgError::new("invalid SVG icon raster size"));
    }
    let opts = CompileOptions {
        current_color,
        stroke_scale: 1.0,
        ..CompileOptions::default()
    };
    let compiled = SvgDocument::from_fragment(body, view_box, &opts)?;
    Ok(IconPlan {
        compiled,
        px,
        current_color,
        stroke_scale: if stroke_scale.is_finite() && stroke_scale > 0.0 {
            stroke_scale
        } else {
            1.0
        },
    })
}

/// Directly renders an icon SVG body fragment into `px x px` straight-alpha sRGB RGBA8 bytes
/// with zero XML string rewriting.
pub fn render_icon_rgba(
    body: &str,
    view_box: [f32; 4],
    px: u32,
    current_color: [u8; 4],
    stroke_scale: f32,
) -> Result<Vec<u8>, SvgError> {
    let plan = compile_icon_plan(body, view_box, px, current_color, stroke_scale)?;
    plan.render_rgba()
}