//! Declarative viewport interaction gizmos and pure-Rust drag state machine.
//!
//! Shared between:
//! - **Level 1 (In-NLE OpenFX 1.4 Viewport Overlays):** drives `OfxInteractSuiteV1`
//!   so users can drag control points, radius rings, rotation levers, resizable boxes,
//!   divider lines, corner pins, wires, polygons, and entire point groups directly inside
//!   any OpenFX host monitor without leaving the timeline.
//! - **Level 2 (`bulldog_studio` Native Interactive Canvas):** renders the exact same
//!   handles, guides, value readouts, and modifier behaviors over live previews inside the
//!   standalone studio window.

use core::f32::consts::TAU;

use crate::math::{RectD, safe_clamp_f32, safe_clamp_f64, safe_div_f32, safe_div_f64};
use crate::param::{ParamDescriptor, ParamKind, ParamSet, ParamValue};

/// Visual shape rendered for an interactive viewport handle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HandleShape {
    Circle,
    Diamond,
    Crosshair,
    Square,
    /// Circular directional ring used for rotation/angle handles.
    Rotate,
    /// Four-way compass diamond used for whole-group translation handles.
    Move,
}

/// Keyboard modifier state passed into pointer drag operations.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct OverlayModifiers {
    /// Axis-lock (H/V) for 2D/group drags, 15° snap for angle drags, 0.05 snap for radius/lines,
    /// or uniform aspect lock for box corner drags.
    pub shift: bool,
    /// Fine precision mode (`0.25x` drag sensitivity).
    pub alt: bool,
    /// Alternate secondary modifier (reserved for symmetric operations).
    pub ctrl: bool,
}

/// How an [`OverlayHandle`] maps between normalized viewport UV (`[0..1]`, Y-up) and effect parameters.
#[derive(Debug, Clone, PartialEq)]
pub enum HandleBinding {
    /// Direct normalized `[u, v]` position bound to `handle.param_name` (`ParamKind::Point2D`).
    Point2D,
    /// Relative `[dx, dy]` offset from an anchor point, bound to `handle.param_name` (`ParamKind::Point2D`).
    Offset2D {
        anchor_param: Option<String>,
        anchor_fallback: [f64; 2],
        scale: f64,
    },
    /// Resizable box corner anchored around `center_param`, bound to `handle.param_name` (`ParamKind::Point2D` size).
    BoxCorner {
        center_param: String,
        half_extent: bool,
        scale: [f64; 2],
    },
    /// Resizable (optionally rotatable) box corner bound to two `ParamKind::Double` params:
    /// `handle.param_name` (width) and `height_param` (height).
    BoxCornerXY {
        center_param: String,
        height_param: String,
        half_extent: bool,
        scale: [f64; 2],
        rotation_param: Option<String>,
    },
    /// Radial distance handle positioned around an anchor, bound to `handle.param_name` (`ParamKind::Double`).
    Radius {
        anchor_param: Option<String>,
        anchor_fallback: [f64; 2],
        angle_deg: f64,
        scale: f64,
    },
    /// Angular lever handle positioned at `arm_radius` from an anchor, bound to `handle.param_name` (`ParamKind::Double` in degrees).
    Angle {
        anchor_param: Option<String>,
        anchor_fallback: [f64; 2],
        arm_radius: f64,
        angle_offset_deg: f64,
    },
    /// Horizontal rule handle positioned at `(x_anchor, value)`, dragging vertically to update `handle.param_name` (`ParamKind::Double`).
    HorizontalLine { x_anchor: f64 },
    /// Vertical rule handle positioned at `(value, y_anchor)`, dragging horizontally to update `handle.param_name` (`ParamKind::Double`).
    VerticalLine { y_anchor: f64 },
    /// Centroid translation handle that moves all listed `ParamKind::Point2D` parameters together.
    GroupMove { param_names: Vec<String> },
}

/// Interactive draggable handle bound to one or more effect parameters.
#[derive(Debug, Clone, PartialEq)]
pub struct OverlayHandle {
    /// Primary parameter name in [`EffectDescriptor::params`] (or label key for [`HandleBinding::GroupMove`]).
    pub param_name: String,
    /// Short display label shown on hover/drag.
    pub label: String,
    /// Linear RGBA color `[r, g, b, a]`.
    pub color: [f32; 4],
    /// Visual handle glyph shape.
    pub shape: HandleShape,
    /// Screen-space hit/draw radius in pixels (default `8.0`).
    pub radius_px: f32,
    /// Mapping between screen coordinates and effect parameters.
    pub binding: HandleBinding,
}

impl OverlayHandle {
    /// Creates a standard circular cyan handle bound to a `Point2D` parameter.
    #[must_use]
    pub fn new(param_name: impl Into<String>, label: impl Into<String>) -> Self {
        Self {
            param_name: param_name.into(),
            label: label.into(),
            color: [0.15, 0.90, 1.0, 1.0],
            shape: HandleShape::Circle,
            radius_px: 8.0,
            binding: HandleBinding::Point2D,
        }
    }

    /// Creates a relative offset handle anchored to `anchor_param` (or `anchor_fallback`).
    #[must_use]
    pub fn offset2d(
        param_name: impl Into<String>,
        label: impl Into<String>,
        anchor_param: Option<&str>,
        anchor_fallback: [f64; 2],
        scale: f64,
    ) -> Self {
        Self {
            param_name: param_name.into(),
            label: label.into(),
            color: [0.25, 0.95, 0.65, 1.0],
            shape: HandleShape::Diamond,
            radius_px: 8.0,
            binding: HandleBinding::Offset2D {
                anchor_param: anchor_param.map(str::to_owned),
                anchor_fallback,
                scale: if scale.is_finite() && scale.abs() > 1e-6 {
                    scale
                } else {
                    1.0
                },
            },
        }
    }

    /// Creates a box-corner resize handle bound to a `Point2D` size parameter around `center_param`.
    #[must_use]
    pub fn box_corner(
        size_param: impl Into<String>,
        label: impl Into<String>,
        center_param: impl Into<String>,
        half_extent: bool,
        scale: [f64; 2],
    ) -> Self {
        Self {
            param_name: size_param.into(),
            label: label.into(),
            color: [1.0, 0.78, 0.20, 1.0],
            shape: HandleShape::Square,
            radius_px: 7.5,
            binding: HandleBinding::BoxCorner {
                center_param: center_param.into(),
                half_extent,
                scale,
            },
        }
    }

    /// Creates a box-corner resize handle bound to separate `width_param` and `height_param` doubles.
    #[must_use]
    pub fn box_corner_xy(
        width_param: impl Into<String>,
        height_param: impl Into<String>,
        label: impl Into<String>,
        center_param: impl Into<String>,
        half_extent: bool,
        scale: [f64; 2],
        rotation_param: Option<&str>,
    ) -> Self {
        Self {
            param_name: width_param.into(),
            label: label.into(),
            color: [1.0, 0.78, 0.20, 1.0],
            shape: HandleShape::Square,
            radius_px: 7.5,
            binding: HandleBinding::BoxCornerXY {
                center_param: center_param.into(),
                height_param: height_param.into(),
                half_extent,
                scale,
                rotation_param: rotation_param.map(str::to_owned),
            },
        }
    }

    /// Creates a radial handle bound to a `Double` radius/length/scale parameter.
    #[must_use]
    pub fn radius(
        param_name: impl Into<String>,
        label: impl Into<String>,
        anchor_param: Option<&str>,
        anchor_fallback: [f64; 2],
        angle_deg: f64,
        scale: f64,
    ) -> Self {
        Self {
            param_name: param_name.into(),
            label: label.into(),
            color: [1.0, 0.72, 0.18, 1.0],
            shape: HandleShape::Diamond,
            radius_px: 7.5,
            binding: HandleBinding::Radius {
                anchor_param: anchor_param.map(str::to_owned),
                anchor_fallback,
                angle_deg,
                scale: if scale.is_finite() && scale.abs() > 1e-6 {
                    scale
                } else {
                    1.0
                },
            },
        }
    }

    /// Creates a rotation lever handle bound to a `Double` angle parameter (degrees).
    #[must_use]
    pub fn angle(
        param_name: impl Into<String>,
        label: impl Into<String>,
        anchor_param: Option<&str>,
        anchor_fallback: [f64; 2],
        arm_radius: f64,
        angle_offset_deg: f64,
    ) -> Self {
        Self {
            param_name: param_name.into(),
            label: label.into(),
            color: [0.45, 0.92, 1.0, 1.0],
            shape: HandleShape::Rotate,
            radius_px: 8.0,
            binding: HandleBinding::Angle {
                anchor_param: anchor_param.map(str::to_owned),
                anchor_fallback,
                arm_radius: safe_clamp_f64(arm_radius, 0.04, 0.45),
                angle_offset_deg,
            },
        }
    }

    /// Creates a vertically draggable handle for a horizontal line parameter (e.g., floor height).
    #[must_use]
    pub fn horizontal_line(
        param_name: impl Into<String>,
        label: impl Into<String>,
        x_anchor: f64,
    ) -> Self {
        Self {
            param_name: param_name.into(),
            label: label.into(),
            color: [1.0, 0.68, 0.22, 1.0],
            shape: HandleShape::Diamond,
            radius_px: 8.0,
            binding: HandleBinding::HorizontalLine {
                x_anchor: safe_clamp_f64(x_anchor, 0.05, 0.95),
            },
        }
    }

    /// Creates a horizontally draggable handle for a vertical divider parameter (e.g., split position).
    #[must_use]
    pub fn vertical_line(
        param_name: impl Into<String>,
        label: impl Into<String>,
        y_anchor: f64,
    ) -> Self {
        Self {
            param_name: param_name.into(),
            label: label.into(),
            color: [1.0, 0.80, 0.22, 1.0],
            shape: HandleShape::Diamond,
            radius_px: 8.5,
            binding: HandleBinding::VerticalLine {
                y_anchor: safe_clamp_f64(y_anchor, 0.05, 0.95),
            },
        }
    }

    /// Creates a centroid handle that translates all listed `Point2D` parameters simultaneously.
    #[must_use]
    pub fn group_move(label: impl Into<String>, param_names: Vec<String>) -> Self {
        let primary = param_names.first().cloned().unwrap_or_default();
        Self {
            param_name: primary,
            label: label.into(),
            color: [0.95, 0.95, 0.98, 0.95],
            shape: HandleShape::Move,
            radius_px: 8.5,
            binding: HandleBinding::GroupMove { param_names },
        }
    }

    /// Sets the handle color.
    #[must_use]
    pub const fn with_color(mut self, color: [f32; 4]) -> Self {
        self.color = color;
        self
    }

    /// Sets the handle visual shape.
    #[must_use]
    pub const fn with_shape(mut self, shape: HandleShape) -> Self {
        self.shape = shape;
        self
    }

    /// Sets the screen-space handle radius in pixels.
    #[must_use]
    pub const fn with_radius_px(mut self, radius_px: f32) -> Self {
        self.radius_px = radius_px;
        self
    }

    /// Returns every parameter name read or written by this handle.
    #[must_use]
    pub fn referenced_params(&self) -> Vec<&str> {
        let mut out = Vec::new();
        match &self.binding {
            HandleBinding::Point2D
            | HandleBinding::HorizontalLine { .. }
            | HandleBinding::VerticalLine { .. } => {
                if !self.param_name.is_empty() {
                    out.push(self.param_name.as_str());
                }
            }
            HandleBinding::Offset2D { anchor_param, .. }
            | HandleBinding::Radius { anchor_param, .. }
            | HandleBinding::Angle { anchor_param, .. } => {
                if !self.param_name.is_empty() {
                    out.push(self.param_name.as_str());
                }
                if let Some(a) = anchor_param.as_deref() {
                    out.push(a);
                }
            }
            HandleBinding::BoxCorner { center_param, .. } => {
                if !self.param_name.is_empty() {
                    out.push(self.param_name.as_str());
                }
                out.push(center_param.as_str());
            }
            HandleBinding::BoxCornerXY {
                center_param,
                height_param,
                rotation_param,
                ..
            } => {
                if !self.param_name.is_empty() {
                    out.push(self.param_name.as_str());
                }
                out.push(height_param.as_str());
                out.push(center_param.as_str());
                if let Some(rot) = rotation_param.as_deref() {
                    out.push(rot);
                }
            }
            HandleBinding::GroupMove { param_names } => {
                for name in param_names {
                    out.push(name.as_str());
                }
            }
        }
        out
    }
}

/// Visual guide line connecting two handles in an [`OverlaySpec`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct OverlaySegment {
    pub from_handle: usize,
    pub to_handle: usize,
    pub color: [f32; 4],
    pub dashed: bool,
}

/// Parametric non-interactive vector guide rendered beneath overlay handles.
#[derive(Debug, Clone, PartialEq)]
pub enum OverlayGuide {
    /// Circle outline around an anchor handle (or fallback point) driven by a `Double` radius param.
    Circle {
        center_handle: Option<usize>,
        center_fallback: [f32; 2],
        radius_param: String,
        radius_scale: f32,
        color: [f32; 4],
        dashed: bool,
    },
    /// Circle centered at `center_handle` passing through `edge_handle`.
    RadialRingBetween {
        center_handle: usize,
        edge_handle: usize,
        color: [f32; 4],
        dashed: bool,
    },
    /// Axis-aligned rectangle or ellipse guide driven by a `Point2D` size param.
    Box {
        center_handle: usize,
        size_param: String,
        size_scale: [f32; 2],
        ellipse: bool,
        color: [f32; 4],
        dashed: bool,
    },
    /// Rotatable rectangle or ellipse guide driven by `width_param` and `height_param` doubles.
    BoxXY {
        center_handle: usize,
        width_param: String,
        height_param: String,
        rotation_param: Option<String>,
        scale: [f32; 2],
        ellipse: bool,
        color: [f32; 4],
        dashed: bool,
    },
    /// Orientation axis / seam line centered on an anchor and angled by `angle_param`.
    SpanLine {
        anchor_handle: Option<usize>,
        anchor_fallback: [f32; 2],
        angle_param: Option<String>,
        angle_offset_deg: f32,
        half_length: f32,
        color: [f32; 4],
        dashed: bool,
    },
    /// Full-width horizontal rule at normalized Y = `y_param`.
    HorizontalRule {
        y_param: String,
        color: [f32; 4],
        dashed: bool,
    },
    /// Full-height (or angled) split rule passing through `(x_param, 0.5)`.
    VerticalRule {
        x_param: String,
        angle_param: Option<String>,
        color: [f32; 4],
        dashed: bool,
    },
}

/// Complete declarative viewport overlay geometry for a plugin instance.
#[derive(Debug, Clone, PartialEq)]
pub struct OverlaySpec {
    pub handles: Vec<OverlayHandle>,
    pub segments: Vec<OverlaySegment>,
    pub guides: Vec<OverlayGuide>,
    pub closed_loop: bool,
}

impl OverlaySpec {
    /// Automatically builds an [`OverlaySpec`] from every [`ParamKind::Point2D`] parameter
    /// in a plugin's descriptor, returning `None` if the plugin exposes no 2D point controls.
    #[must_use]
    pub fn from_descriptor_params(params: &[ParamDescriptor]) -> Option<Self> {
        let mut handles = Vec::new();
        for p in params {
            if matches!(p.kind, ParamKind::Point2D { .. }) {
                handles.push(OverlayHandle::new(&p.name, &p.label));
            }
        }
        if handles.is_empty() {
            None
        } else {
            Some(Self {
                handles,
                segments: Vec::new(),
                guides: Vec::new(),
                closed_loop: false,
            })
        }
    }

    /// Creates a custom overlay from handles, segments, and parametric guides.
    #[must_use]
    pub fn new(
        handles: Vec<OverlayHandle>,
        segments: Vec<OverlaySegment>,
        guides: Vec<OverlayGuide>,
    ) -> Self {
        Self {
            handles,
            segments,
            guides,
            closed_loop: false,
        }
    }

    /// Creates a connected segment overlay between two handles (`A -> B`).
    #[must_use]
    pub fn segment(a: OverlayHandle, b: OverlayHandle, color: [f32; 4], dashed: bool) -> Self {
        Self {
            handles: vec![a, b],
            segments: vec![OverlaySegment {
                from_handle: 0,
                to_handle: 1,
                color,
                dashed,
            }],
            guides: Vec::new(),
            closed_loop: false,
        }
    }

    /// Creates an open polyline connecting `handles[0] -> handles[1] -> ...`.
    #[must_use]
    pub fn polyline(handles: Vec<OverlayHandle>, color: [f32; 4], dashed: bool) -> Self {
        let mut segments = Vec::with_capacity(handles.len().saturating_sub(1));
        for i in 0..handles.len().saturating_sub(1) {
            segments.push(OverlaySegment {
                from_handle: i,
                to_handle: i + 1,
                color,
                dashed,
            });
        }
        Self {
            handles,
            segments,
            guides: Vec::new(),
            closed_loop: false,
        }
    }

    /// Creates a closed polygon loop connecting all handles cyclically.
    #[must_use]
    pub fn polygon(handles: Vec<OverlayHandle>, color: [f32; 4]) -> Self {
        let n = handles.len();
        let mut segments = Vec::with_capacity(n);
        if n >= 2 {
            for i in 0..n {
                segments.push(OverlaySegment {
                    from_handle: i,
                    to_handle: (i + 1) % n,
                    color,
                    dashed: false,
                });
            }
        }
        Self {
            handles,
            segments,
            guides: Vec::new(),
            closed_loop: true,
        }
    }

    /// Appends a centroid [`HandleBinding::GroupMove`] handle that translates all current `Point2D` handles together.
    #[must_use]
    pub fn with_group_move(mut self, label: impl Into<String>) -> Self {
        let names: Vec<String> = self
            .handles
            .iter()
            .filter(|h| matches!(h.binding, HandleBinding::Point2D))
            .map(|h| h.param_name.clone())
            .collect();
        if names.len() >= 2 {
            self.handles.push(OverlayHandle::group_move(label, names));
        }
        self
    }

    /// Appends a parametric [`OverlayGuide`].
    #[must_use]
    pub fn with_guide(mut self, guide: OverlayGuide) -> Self {
        self.guides.push(guide);
        self
    }

    /// Appends an extra [`OverlayHandle`].
    #[must_use]
    pub fn with_handle(mut self, handle: OverlayHandle) -> Self {
        self.handles.push(handle);
        self
    }

    /// Appends a guide segment between two handles.
    #[must_use]
    pub fn with_segment(
        mut self,
        from_handle: usize,
        to_handle: usize,
        color: [f32; 4],
        dashed: bool,
    ) -> Self {
        self.segments.push(OverlaySegment {
            from_handle,
            to_handle,
            color,
            dashed,
        });
        self
    }

    /// Returns a deduplicated ordered list of all parameter names slaved to this overlay
    /// (for OpenFX `OfxInteractPropSlaveToParam`).
    #[must_use]
    pub fn slave_param_names(&self) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        let mut push_unique = |name: &str| {
            if !name.is_empty() && !out.iter().any(|existing| existing == name) {
                out.push(name.to_owned());
            }
        };
        for h in &self.handles {
            for p in h.referenced_params() {
                push_unique(p);
            }
        }
        for g in &self.guides {
            match g {
                OverlayGuide::Circle { radius_param, .. } => push_unique(radius_param),
                OverlayGuide::Box { size_param, .. } => push_unique(size_param),
                OverlayGuide::BoxXY {
                    width_param,
                    height_param,
                    rotation_param,
                    ..
                } => {
                    push_unique(width_param);
                    push_unique(height_param);
                    if let Some(r) = rotation_param.as_deref() {
                        push_unique(r);
                    }
                }
                OverlayGuide::SpanLine { angle_param, .. } => {
                    if let Some(a) = angle_param.as_deref() {
                        push_unique(a);
                    }
                }
                OverlayGuide::HorizontalRule { y_param, .. } => push_unique(y_param),
                OverlayGuide::VerticalRule {
                    x_param,
                    angle_param,
                    ..
                } => {
                    push_unique(x_param);
                    if let Some(a) = angle_param.as_deref() {
                        push_unique(a);
                    }
                }
                OverlayGuide::RadialRingBetween { .. } => {}
            }
        }
        out
    }
}

/// Platform-independent vector drawing primitive in normalized `[0.0..1.0]` frame coordinates.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum OverlayDrawCmd {
    Line {
        a: [f32; 2],
        b: [f32; 2],
        color: [f32; 4],
        dashed: bool,
        width_px: f32,
    },
    Circle {
        center: [f32; 2],
        radius: [f32; 2],
        color: [f32; 4],
        dashed: bool,
        width_px: f32,
    },
    Handle {
        pos: [f32; 2],
        radius_px: f32,
        color: [f32; 4],
        shape: HandleShape,
        hovered: bool,
        active: bool,
    },
}

/// Single parameter mutation emitted by an interactive handle drag or reset.
#[derive(Debug, Clone, PartialEq)]
pub struct OverlayParamUpdate {
    pub param_name: String,
    pub value: ParamValue,
}

/// Result of processing a pointer move event in [`OverlaySession`].
#[derive(Debug, Clone, PartialEq)]
pub enum OverlayMotionResult {
    /// Active drag mutated one or more bound parameters (`Point2D` and/or `Double`).
    Updated {
        updates: Vec<OverlayParamUpdate>,
        readout: String,
    },
    /// Hover highlight changed and the viewport should redraw.
    HoverChanged,
    /// Pointer movement did not alter overlay state.
    NoChange,
}

/// Converts a canonical OpenFX coordinate `(cx, cy)` to normalized UV `[0.0..1.0]` within `rod`.
#[must_use]
pub fn canonical_to_norm(cx: f64, cy: f64, rod: RectD) -> [f64; 2] {
    let w = rod.width();
    let h = rod.height();
    let u = safe_div_f64(cx - rod.x1, w, 0.5);
    let v = safe_div_f64(cy - rod.y1, h, 0.5);
    [u, v]
}

/// Converts normalized UV `[u, v]` back to canonical OpenFX coordinates within `rod`.
#[must_use]
pub fn norm_to_canonical(u: f64, v: f64, rod: RectD) -> [f64; 2] {
    [rod.x1 + u * rod.width(), rod.y1 + v * rod.height()]
}

/// Evaluates the current normalized `[u, v]` position of a `Point2D` param from `params` + `descriptors`.
#[must_use]
pub fn resolve_point_param(
    param_name: &str,
    params: &ParamSet,
    descriptors: &[ParamDescriptor],
) -> Option<([f64; 2], [f64; 2], [f64; 2])> {
    let desc = descriptors.iter().find(|d| d.name == param_name)?;
    let ParamKind::Point2D { default, min, max } = desc.kind else {
        return None;
    };
    let val = params.get_point2d(param_name, default, min, max);
    Some(([f64::from(val[0]), f64::from(val[1])], min, max))
}

/// Evaluates the current value and bounds `(val, default, min, max)` of a `Double` param.
#[must_use]
pub fn resolve_double_param(
    param_name: &str,
    params: &ParamSet,
    descriptors: &[ParamDescriptor],
) -> Option<(f64, f64, f64, f64)> {
    let desc = descriptors.iter().find(|d| d.name == param_name)?;
    let ParamKind::Double {
        default, min, max, ..
    } = desc.kind
    else {
        return None;
    };
    let val = params.get_double(param_name, default, min, max);
    Some((val, default, min, max))
}

fn resolve_anchor(
    anchor_param: Option<&str>,
    fallback: [f64; 2],
    params: &ParamSet,
    descriptors: &[ParamDescriptor],
) -> [f64; 2] {
    if let Some(name) = anchor_param
        && let Some((pos, _, _)) = resolve_point_param(name, params, descriptors)
    {
        return pos;
    }
    fallback
}

/// Evaluates the normalized UV `[u, v]` screen position of any [`OverlayHandle`].
#[must_use]
pub fn resolve_handle_position(
    handle: &OverlayHandle,
    params: &ParamSet,
    descriptors: &[ParamDescriptor],
) -> Option<[f64; 2]> {
    match &handle.binding {
        HandleBinding::Point2D => {
            resolve_point_param(&handle.param_name, params, descriptors).map(|(p, _, _)| p)
        }
        HandleBinding::Offset2D {
            anchor_param,
            anchor_fallback,
            scale,
        } => {
            let anchor = resolve_anchor(
                anchor_param.as_deref(),
                *anchor_fallback,
                params,
                descriptors,
            );
            let (off, _, _) = resolve_point_param(&handle.param_name, params, descriptors)?;
            Some([anchor[0] + off[0] * scale, anchor[1] + off[1] * scale])
        }
        HandleBinding::BoxCorner {
            center_param,
            half_extent,
            scale,
        } => {
            let (center, _, _) = resolve_point_param(center_param, params, descriptors)?;
            let (size, _, _) = resolve_point_param(&handle.param_name, params, descriptors)?;
            let factor = if *half_extent { 0.5 } else { 1.0 };
            Some([
                center[0] + size[0] * factor * scale[0],
                center[1] + size[1] * factor * scale[1],
            ])
        }
        HandleBinding::BoxCornerXY {
            center_param,
            height_param,
            half_extent,
            scale,
            rotation_param,
        } => {
            let (center, _, _) = resolve_point_param(center_param, params, descriptors)?;
            let (w, _, _, _) = resolve_double_param(&handle.param_name, params, descriptors)?;
            let (h, _, _, _) = resolve_double_param(height_param, params, descriptors)?;
            let factor = if *half_extent { 0.5 } else { 1.0 };
            let lx = w * factor * scale[0];
            let ly = h * factor * scale[1];
            let rot_deg = rotation_param
                .as_deref()
                .and_then(|r| resolve_double_param(r, params, descriptors))
                .map_or(0.0, |(v, _, _, _)| v);
            let (s, c) = rot_deg.to_radians().sin_cos();
            Some([center[0] + lx * c - ly * s, center[1] + lx * s + ly * c])
        }
        HandleBinding::Radius {
            anchor_param,
            anchor_fallback,
            angle_deg,
            scale,
        } => {
            let anchor = resolve_anchor(
                anchor_param.as_deref(),
                *anchor_fallback,
                params,
                descriptors,
            );
            let (val, _, _, _) = resolve_double_param(&handle.param_name, params, descriptors)?;
            let rad = angle_deg.to_radians();
            let r = (val * scale).max(0.0);
            Some([anchor[0] + r * rad.cos(), anchor[1] + r * rad.sin()])
        }
        HandleBinding::Angle {
            anchor_param,
            anchor_fallback,
            arm_radius,
            angle_offset_deg,
        } => {
            let anchor = resolve_anchor(
                anchor_param.as_deref(),
                *anchor_fallback,
                params,
                descriptors,
            );
            let (val, _, _, _) = resolve_double_param(&handle.param_name, params, descriptors)?;
            let rad = (val + angle_offset_deg).to_radians();
            Some([
                anchor[0] + arm_radius * rad.cos(),
                anchor[1] + arm_radius * rad.sin(),
            ])
        }
        HandleBinding::HorizontalLine { x_anchor } => {
            let (val, _, _, _) = resolve_double_param(&handle.param_name, params, descriptors)?;
            Some([*x_anchor, val])
        }
        HandleBinding::VerticalLine { y_anchor } => {
            let (val, _, _, _) = resolve_double_param(&handle.param_name, params, descriptors)?;
            Some([val, *y_anchor])
        }
        HandleBinding::GroupMove { param_names } => {
            let mut sum_x = 0.0_f64;
            let mut sum_y = 0.0_f64;
            let mut count = 0usize;
            for name in param_names {
                if let Some((p, _, _)) = resolve_point_param(name, params, descriptors) {
                    sum_x += p[0];
                    sum_y += p[1];
                    count += 1;
                }
            }
            if count == 0 {
                None
            } else {
                let inv = 1.0 / (count as f64);
                Some([sum_x * inv, sum_y * inv])
            }
        }
    }
}

/// Formats a compact human-readable value readout for a handle's bound parameter(s).
#[must_use]
pub fn format_handle_readout(
    handle: &OverlayHandle,
    params: &ParamSet,
    descriptors: &[ParamDescriptor],
) -> Option<String> {
    match &handle.binding {
        HandleBinding::Point2D | HandleBinding::Offset2D { .. } => {
            let (p, _, _) = resolve_point_param(&handle.param_name, params, descriptors)?;
            Some(format!("{:.2}, {:.2}", p[0], p[1]))
        }
        HandleBinding::BoxCorner { .. } => {
            let (s, _, _) = resolve_point_param(&handle.param_name, params, descriptors)?;
            Some(format!("{:.2} x {:.2}", s[0], s[1]))
        }
        HandleBinding::BoxCornerXY { height_param, .. } => {
            let (w, _, _, _) = resolve_double_param(&handle.param_name, params, descriptors)?;
            let (h, _, _, _) = resolve_double_param(height_param, params, descriptors)?;
            Some(format!("{w:.2} x {h:.2}"))
        }
        HandleBinding::Radius { .. } => {
            let (r, _, _, _) = resolve_double_param(&handle.param_name, params, descriptors)?;
            Some(format!("{r:.3}"))
        }
        HandleBinding::Angle { .. } => {
            let (deg, _, _, _) = resolve_double_param(&handle.param_name, params, descriptors)?;
            Some(format!("{deg:.1}°"))
        }
        HandleBinding::HorizontalLine { .. } => {
            let (y, _, _, _) = resolve_double_param(&handle.param_name, params, descriptors)?;
            Some(format!("Y {y:.2}"))
        }
        HandleBinding::VerticalLine { .. } => {
            let (x, _, _, _) = resolve_double_param(&handle.param_name, params, descriptors)?;
            Some(format!("X {x:.2}"))
        }
        HandleBinding::GroupMove { .. } => {
            let c = resolve_handle_position(handle, params, descriptors)?;
            Some(format!("Center {:.2}, {:.2}", c[0], c[1]))
        }
    }
}

/// Builds default-reset [`OverlayParamUpdate`]s for a handle's bound parameter(s).
#[must_use]
pub fn default_reset_updates_for_handle(
    handle: &OverlayHandle,
    descriptors: &[ParamDescriptor],
) -> Vec<OverlayParamUpdate> {
    let mut updates = Vec::new();
    let push_default = |name: &str, out: &mut Vec<OverlayParamUpdate>| {
        if let Some(desc) = descriptors.iter().find(|d| d.name == name) {
            let val = match &desc.kind {
                ParamKind::Point2D { default, .. } => Some(ParamValue::Point2D(*default)),
                ParamKind::Double { default, .. } => Some(ParamValue::Double(*default)),
                _ => None,
            };
            if let Some(value) = val {
                out.push(OverlayParamUpdate {
                    param_name: name.to_owned(),
                    value,
                });
            }
        }
    };

    match &handle.binding {
        HandleBinding::Point2D
        | HandleBinding::Offset2D { .. }
        | HandleBinding::BoxCorner { .. }
        | HandleBinding::Radius { .. }
        | HandleBinding::Angle { .. }
        | HandleBinding::HorizontalLine { .. }
        | HandleBinding::VerticalLine { .. } => push_default(&handle.param_name, &mut updates),
        HandleBinding::BoxCornerXY { height_param, .. } => {
            push_default(&handle.param_name, &mut updates);
            push_default(height_param, &mut updates);
        }
        HandleBinding::GroupMove { param_names } => {
            for name in param_names {
                push_default(name, &mut updates);
            }
        }
    }

    updates
}

#[derive(Debug, Clone)]
struct GroupPointSnapshot {
    name: String,
    start_val: [f64; 2],
    min: [f64; 2],
    max: [f64; 2],
}

/// Pure-Rust interactive drag and hover state machine for viewport handles.
#[derive(Debug, Default, Clone)]
pub struct OverlaySession {
    hovered: Option<usize>,
    active: Option<usize>,
    drag_offset: [f64; 2],
    drag_start_pointer: [f64; 2],
    drag_start_handle_pos: [f64; 2],
    drag_start_group: Vec<GroupPointSnapshot>,
}

impl OverlaySession {
    /// Creates a fresh idle overlay session.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            hovered: None,
            active: None,
            drag_offset: [0.0, 0.0],
            drag_start_pointer: [0.0, 0.0],
            drag_start_handle_pos: [0.0, 0.0],
            drag_start_group: Vec::new(),
        }
    }

    /// Currently hovered handle index, if any.
    #[must_use]
    pub const fn hovered(&self) -> Option<usize> {
        self.hovered
    }

    /// Currently dragged handle index, if any.
    #[must_use]
    pub const fn active(&self) -> Option<usize> {
        self.active
    }

    /// Returns the index of the closest handle within `(hit_rx, hit_ry)` in normalized UV units.
    ///
    /// When multiple handles overlap, prefers specific handles over [`HandleBinding::GroupMove`]
    /// unless the pointer is closer to the group handle.
    #[must_use]
    pub fn hit_test(
        norm_pos: [f64; 2],
        spec: &OverlaySpec,
        params: &ParamSet,
        descriptors: &[ParamDescriptor],
        hit_radius_uv: [f64; 2],
    ) -> Option<usize> {
        if !norm_pos[0].is_finite() || !norm_pos[1].is_finite() {
            return None;
        }
        let rx = hit_radius_uv[0].abs().max(1e-4);
        let ry = hit_radius_uv[1].abs().max(1e-4);
        let mut best_idx = None;
        let mut best_score = 1.0_f64;

        for (idx, handle) in spec.handles.iter().enumerate() {
            let Some(pos) = resolve_handle_position(handle, params, descriptors) else {
                continue;
            };
            let dx = (norm_pos[0] - pos[0]) / rx;
            let dy = (norm_pos[1] - pos[1]) / ry;
            let d2 = dx * dx + dy * dy;
            if d2 <= 1.0 {
                // Slight tie-breaker penalty for GroupMove so vertex handles remain easy to grab
                // even when a polygon collapses near its centroid.
                let score = if matches!(handle.binding, HandleBinding::GroupMove { .. }) {
                    d2 + 0.02
                } else {
                    d2
                };
                if score <= best_score {
                    best_score = score;
                    best_idx = Some(idx);
                }
            }
        }
        best_idx
    }

    /// Handles pointer press at `norm_pos`. Returns `true` if a handle was captured for dragging.
    pub fn pen_down(
        &mut self,
        norm_pos: [f64; 2],
        spec: &OverlaySpec,
        params: &ParamSet,
        descriptors: &[ParamDescriptor],
        hit_radius_uv: [f64; 2],
    ) -> bool {
        if let Some(idx) = Self::hit_test(norm_pos, spec, params, descriptors, hit_radius_uv)
            && let Some(handle) = spec.handles.get(idx)
            && let Some(pos) = resolve_handle_position(handle, params, descriptors)
        {
            self.active = Some(idx);
            self.hovered = Some(idx);
            self.drag_offset = [pos[0] - norm_pos[0], pos[1] - norm_pos[1]];
            self.drag_start_pointer = norm_pos;
            self.drag_start_handle_pos = pos;
            self.drag_start_group.clear();

            if let HandleBinding::GroupMove { param_names } = &handle.binding {
                for name in param_names {
                    if let Some((val, min, max)) = resolve_point_param(name, params, descriptors) {
                        self.drag_start_group.push(GroupPointSnapshot {
                            name: name.clone(),
                            start_val: val,
                            min,
                            max,
                        });
                    }
                }
            }
            return true;
        }
        self.active = None;
        self.drag_start_group.clear();
        false
    }

    /// Handles pointer movement at `norm_pos` with default (no) keyboard modifiers.
    pub fn pen_motion(
        &mut self,
        norm_pos: [f64; 2],
        spec: &OverlaySpec,
        params: &ParamSet,
        descriptors: &[ParamDescriptor],
        hit_radius_uv: [f64; 2],
    ) -> OverlayMotionResult {
        self.pen_motion_with_modifiers(
            norm_pos,
            spec,
            params,
            descriptors,
            hit_radius_uv,
            OverlayModifiers::default(),
        )
    }

    /// Handles pointer movement at `norm_pos` with optional Shift/Alt/Ctrl modifiers,
    /// returning parameter updates or hover changes.
    pub fn pen_motion_with_modifiers(
        &mut self,
        norm_pos: [f64; 2],
        spec: &OverlaySpec,
        params: &ParamSet,
        descriptors: &[ParamDescriptor],
        hit_radius_uv: [f64; 2],
        modifiers: OverlayModifiers,
    ) -> OverlayMotionResult {
        if !norm_pos[0].is_finite() || !norm_pos[1].is_finite() {
            return OverlayMotionResult::NoChange;
        }

        if let Some(active_idx) = self.active {
            if let Some(handle) = spec.handles.get(active_idx) {
                let sensitivity = if modifiers.alt { 0.25 } else { 1.0 };
                let raw_delta = [
                    (norm_pos[0] - self.drag_start_pointer[0]) * sensitivity,
                    (norm_pos[1] - self.drag_start_pointer[1]) * sensitivity,
                ];
                let effective_pos = [
                    self.drag_start_handle_pos[0] + raw_delta[0],
                    self.drag_start_handle_pos[1] + raw_delta[1],
                ];

                if let Some((updates, readout)) = self.compute_drag_updates(
                    handle,
                    effective_pos,
                    raw_delta,
                    params,
                    descriptors,
                    modifiers,
                ) {
                    return OverlayMotionResult::Updated { updates, readout };
                }
            }
            self.active = None;
            self.drag_start_group.clear();
        }

        let new_hover = Self::hit_test(norm_pos, spec, params, descriptors, hit_radius_uv);
        if new_hover != self.hovered {
            self.hovered = new_hover;
            OverlayMotionResult::HoverChanged
        } else {
            OverlayMotionResult::NoChange
        }
    }

    fn compute_drag_updates(
        &self,
        handle: &OverlayHandle,
        effective_pos: [f64; 2],
        raw_delta: [f64; 2],
        params: &ParamSet,
        descriptors: &[ParamDescriptor],
        modifiers: OverlayModifiers,
    ) -> Option<(Vec<OverlayParamUpdate>, String)> {
        let locked_delta = if modifiers.shift {
            if raw_delta[0].abs() >= raw_delta[1].abs() {
                [raw_delta[0], 0.0]
            } else {
                [0.0, raw_delta[1]]
            }
        } else {
            raw_delta
        };

        match &handle.binding {
            HandleBinding::Point2D => {
                let (_, min, max) = resolve_point_param(&handle.param_name, params, descriptors)?;
                let target = [
                    self.drag_start_handle_pos[0] + locked_delta[0],
                    self.drag_start_handle_pos[1] + locked_delta[1],
                ];
                let nx = safe_clamp_f64(target[0], min[0], max[0]);
                let ny = safe_clamp_f64(target[1], min[1], max[1]);
                Some((
                    vec![OverlayParamUpdate {
                        param_name: handle.param_name.clone(),
                        value: ParamValue::Point2D([nx, ny]),
                    }],
                    format!("{nx:.2}, {ny:.2}"),
                ))
            }
            HandleBinding::Offset2D {
                anchor_param,
                anchor_fallback,
                scale,
            } => {
                let (_, min, max) = resolve_point_param(&handle.param_name, params, descriptors)?;
                let anchor = resolve_anchor(
                    anchor_param.as_deref(),
                    *anchor_fallback,
                    params,
                    descriptors,
                );
                let target = [
                    self.drag_start_handle_pos[0] + locked_delta[0],
                    self.drag_start_handle_pos[1] + locked_delta[1],
                ];
                let inv_s = safe_div_f64(1.0, *scale, 1.0);
                let ox = safe_clamp_f64((target[0] - anchor[0]) * inv_s, min[0], max[0]);
                let oy = safe_clamp_f64((target[1] - anchor[1]) * inv_s, min[1], max[1]);
                Some((
                    vec![OverlayParamUpdate {
                        param_name: handle.param_name.clone(),
                        value: ParamValue::Point2D([ox, oy]),
                    }],
                    format!("{ox:+.2}, {oy:+.2}"),
                ))
            }
            HandleBinding::BoxCorner {
                center_param,
                half_extent,
                scale,
            } => {
                let (center, _, _) = resolve_point_param(center_param, params, descriptors)?;
                let (_, min, max) = resolve_point_param(&handle.param_name, params, descriptors)?;
                let factor = if *half_extent { 0.5 } else { 1.0 };
                let sx = safe_div_f64(1.0, factor * scale[0], 1.0);
                let sy = safe_div_f64(1.0, factor * scale[1], 1.0);
                let mut w = (effective_pos[0] - center[0]).abs() * sx;
                let mut h = (effective_pos[1] - center[1]).abs() * sy;
                if modifiers.shift {
                    let m = w.max(h);
                    w = m;
                    h = m;
                }
                let cw = safe_clamp_f64(w, min[0], max[0]);
                let ch = safe_clamp_f64(h, min[1], max[1]);
                Some((
                    vec![OverlayParamUpdate {
                        param_name: handle.param_name.clone(),
                        value: ParamValue::Point2D([cw, ch]),
                    }],
                    format!("{cw:.2} x {ch:.2}"),
                ))
            }
            HandleBinding::BoxCornerXY {
                center_param,
                height_param,
                half_extent,
                scale,
                rotation_param,
            } => {
                let (center, _, _) = resolve_point_param(center_param, params, descriptors)?;
                let (_, _, w_min, w_max) =
                    resolve_double_param(&handle.param_name, params, descriptors)?;
                let (_, _, h_min, h_max) = resolve_double_param(height_param, params, descriptors)?;
                let rot_deg = rotation_param
                    .as_deref()
                    .and_then(|r| resolve_double_param(r, params, descriptors))
                    .map_or(0.0, |(v, _, _, _)| v);
                let (s, c) = (-rot_deg).to_radians().sin_cos();
                let dx = effective_pos[0] - center[0];
                let dy = effective_pos[1] - center[1];
                let local_x = dx * c - dy * s;
                let local_y = dx * s + dy * c;

                let factor = if *half_extent { 0.5 } else { 1.0 };
                let mut w = local_x.abs() * safe_div_f64(1.0, factor * scale[0], 1.0);
                let mut h = local_y.abs() * safe_div_f64(1.0, factor * scale[1], 1.0);
                if modifiers.shift {
                    let m = w.max(h);
                    w = m;
                    h = m;
                }
                let cw = safe_clamp_f64(w, w_min, w_max);
                let ch = safe_clamp_f64(h, h_min, h_max);
                Some((
                    vec![
                        OverlayParamUpdate {
                            param_name: handle.param_name.clone(),
                            value: ParamValue::Double(cw),
                        },
                        OverlayParamUpdate {
                            param_name: height_param.clone(),
                            value: ParamValue::Double(ch),
                        },
                    ],
                    format!("{cw:.2} x {ch:.2}"),
                ))
            }
            HandleBinding::Radius {
                anchor_param,
                anchor_fallback,
                scale,
                ..
            } => {
                let anchor = resolve_anchor(
                    anchor_param.as_deref(),
                    *anchor_fallback,
                    params,
                    descriptors,
                );
                let (_, _, min, max) =
                    resolve_double_param(&handle.param_name, params, descriptors)?;
                let dist = (effective_pos[0] - anchor[0]).hypot(effective_pos[1] - anchor[1]);
                let mut r = safe_div_f64(dist, *scale, min);
                if modifiers.shift {
                    r = (r * 20.0).round() / 20.0;
                }
                let clamped = safe_clamp_f64(r, min, max);
                Some((
                    vec![OverlayParamUpdate {
                        param_name: handle.param_name.clone(),
                        value: ParamValue::Double(clamped),
                    }],
                    format!("{clamped:.3}"),
                ))
            }
            HandleBinding::Angle {
                anchor_param,
                anchor_fallback,
                angle_offset_deg,
                ..
            } => {
                let anchor = resolve_anchor(
                    anchor_param.as_deref(),
                    *anchor_fallback,
                    params,
                    descriptors,
                );
                let (_, _, min, max) =
                    resolve_double_param(&handle.param_name, params, descriptors)?;
                let dx = effective_pos[0] - anchor[0];
                let dy = effective_pos[1] - anchor[1];
                if dx.hypot(dy) <= 1e-6 {
                    return None;
                }
                let mut deg = dy.atan2(dx).to_degrees() - angle_offset_deg;
                // Wrap smoothly into [-180, 180] before clamping to parameter range.
                deg = ((deg + 180.0).rem_euclid(360.0)) - 180.0;
                if modifiers.shift {
                    deg = (deg / 15.0).round() * 15.0;
                }
                let clamped = safe_clamp_f64(deg, min, max);
                Some((
                    vec![OverlayParamUpdate {
                        param_name: handle.param_name.clone(),
                        value: ParamValue::Double(clamped),
                    }],
                    format!("{clamped:.1}°"),
                ))
            }
            HandleBinding::HorizontalLine { .. } => {
                let (_, _, min, max) =
                    resolve_double_param(&handle.param_name, params, descriptors)?;
                let mut y = effective_pos[1];
                if modifiers.shift {
                    y = (y * 20.0).round() / 20.0;
                }
                let clamped = safe_clamp_f64(y, min, max);
                Some((
                    vec![OverlayParamUpdate {
                        param_name: handle.param_name.clone(),
                        value: ParamValue::Double(clamped),
                    }],
                    format!("Y {clamped:.2}"),
                ))
            }
            HandleBinding::VerticalLine { .. } => {
                let (_, _, min, max) =
                    resolve_double_param(&handle.param_name, params, descriptors)?;
                let mut x = effective_pos[0];
                if modifiers.shift {
                    x = (x * 20.0).round() / 20.0;
                }
                let clamped = safe_clamp_f64(x, min, max);
                Some((
                    vec![OverlayParamUpdate {
                        param_name: handle.param_name.clone(),
                        value: ParamValue::Double(clamped),
                    }],
                    format!("X {clamped:.2}"),
                ))
            }
            HandleBinding::GroupMove { .. } => {
                if self.drag_start_group.is_empty() {
                    return None;
                }
                let mut updates = Vec::with_capacity(self.drag_start_group.len());
                for snap in &self.drag_start_group {
                    let nx = safe_clamp_f64(
                        snap.start_val[0] + locked_delta[0],
                        snap.min[0],
                        snap.max[0],
                    );
                    let ny = safe_clamp_f64(
                        snap.start_val[1] + locked_delta[1],
                        snap.min[1],
                        snap.max[1],
                    );
                    updates.push(OverlayParamUpdate {
                        param_name: snap.name.clone(),
                        value: ParamValue::Point2D([nx, ny]),
                    });
                }
                Some((
                    updates,
                    format!("Δ {:+.2}, {:+.2}", locked_delta[0], locked_delta[1]),
                ))
            }
        }
    }

    /// Resets the handle hit at `norm_pos` back to its descriptor default value(s).
    pub fn reset_handle_at(
        &mut self,
        norm_pos: [f64; 2],
        spec: &OverlaySpec,
        params: &ParamSet,
        descriptors: &[ParamDescriptor],
        hit_radius_uv: [f64; 2],
    ) -> Option<(String, Vec<OverlayParamUpdate>)> {
        let idx = Self::hit_test(norm_pos, spec, params, descriptors, hit_radius_uv)?;
        let handle = spec.handles.get(idx)?;
        let updates = default_reset_updates_for_handle(handle, descriptors);
        if updates.is_empty() {
            None
        } else {
            self.active = None;
            self.drag_start_group.clear();
            Some((handle.label.clone(), updates))
        }
    }

    /// Resets the currently hovered (or active) handle back to its descriptor default value(s).
    pub fn reset_hovered_handle(
        &mut self,
        spec: &OverlaySpec,
        descriptors: &[ParamDescriptor],
    ) -> Option<(String, Vec<OverlayParamUpdate>)> {
        let idx = self.active.or(self.hovered)?;
        let handle = spec.handles.get(idx)?;
        let updates = default_reset_updates_for_handle(handle, descriptors);
        if updates.is_empty() {
            None
        } else {
            self.active = None;
            self.drag_start_group.clear();
            Some((handle.label.clone(), updates))
        }
    }

    /// Handles pointer release. Returns `true` if a drag was active and ended.
    pub fn pen_up(&mut self) -> bool {
        self.drag_start_group.clear();
        self.active.take().is_some()
    }

    /// Clears hover and active drag state when the viewport loses focus.
    pub fn lose_focus(&mut self) -> bool {
        let changed = self.active.is_some() || self.hovered.is_some();
        self.active = None;
        self.hovered = None;
        self.drag_start_group.clear();
        changed
    }

    /// Emits ordered normalized vector draw primitives for rendering the overlay.
    #[must_use]
    pub fn build_draw_commands(
        &self,
        spec: &OverlaySpec,
        params: &ParamSet,
        descriptors: &[ParamDescriptor],
    ) -> Vec<OverlayDrawCmd> {
        let mut positions: Vec<Option<[f32; 2]>> = Vec::with_capacity(spec.handles.len());
        for handle in &spec.handles {
            let pos = resolve_handle_position(handle, params, descriptors)
                .map(|p| [p[0] as f32, p[1] as f32]);
            positions.push(pos);
        }

        let mut cmds = Vec::with_capacity(
            spec.guides.len() * 4 + spec.segments.len() + spec.handles.len() * 2,
        );

        // 1. Parametric guides beneath segments and handles.
        for guide in &spec.guides {
            emit_guide_commands(guide, &positions, params, descriptors, &mut cmds);
        }

        // 2. Connecting segments between handles.
        for seg in &spec.segments {
            if let (Some(Some(a)), Some(Some(b))) = (
                positions.get(seg.from_handle).copied(),
                positions.get(seg.to_handle).copied(),
            ) {
                cmds.push(OverlayDrawCmd::Line {
                    a,
                    b,
                    color: seg.color,
                    dashed: seg.dashed,
                    width_px: 1.75,
                });
            }
        }

        // 3. Automatic subtle arm lines for Offset2D / Angle / Radius handles pointing back to anchor.
        for (handle, maybe_pos) in spec.handles.iter().zip(positions.iter()) {
            let Some(pos) = *maybe_pos else {
                continue;
            };
            match &handle.binding {
                HandleBinding::Angle {
                    anchor_param,
                    anchor_fallback,
                    ..
                }
                | HandleBinding::Radius {
                    anchor_param,
                    anchor_fallback,
                    ..
                }
                | HandleBinding::Offset2D {
                    anchor_param,
                    anchor_fallback,
                    ..
                } => {
                    let anchor = resolve_anchor(
                        anchor_param.as_deref(),
                        *anchor_fallback,
                        params,
                        descriptors,
                    );
                    let a = [anchor[0] as f32, anchor[1] as f32];
                    let col = [
                        handle.color[0],
                        handle.color[1],
                        handle.color[2],
                        (handle.color[3] * 0.72).min(1.0),
                    ];
                    cmds.push(OverlayDrawCmd::Line {
                        a,
                        b: pos,
                        color: col,
                        dashed: matches!(handle.binding, HandleBinding::Offset2D { .. }),
                        width_px: 1.5,
                    });
                }
                _ => {}
            }
        }

        // 4. Interactive draggable handles on top.
        for (idx, (handle, maybe_pos)) in spec.handles.iter().zip(positions.iter()).enumerate() {
            let Some(pos) = *maybe_pos else {
                continue;
            };
            cmds.push(OverlayDrawCmd::Handle {
                pos,
                radius_px: safe_clamp_f32(handle.radius_px, 4.0, 24.0),
                color: handle.color,
                shape: handle.shape,
                hovered: self.hovered == Some(idx),
                active: self.active == Some(idx),
            });
        }

        cmds
    }
}

fn emit_guide_commands(
    guide: &OverlayGuide,
    positions: &[Option<[f32; 2]>],
    params: &ParamSet,
    descriptors: &[ParamDescriptor],
    cmds: &mut Vec<OverlayDrawCmd>,
) {
    match guide {
        OverlayGuide::Circle {
            center_handle,
            center_fallback,
            radius_param,
            radius_scale,
            color,
            dashed,
        } => {
            let center = center_handle
                .and_then(|idx| positions.get(idx).copied().flatten())
                .unwrap_or(*center_fallback);
            if let Some((val, _, _, _)) = resolve_double_param(radius_param, params, descriptors) {
                let r = ((val as f32) * (*radius_scale)).abs();
                if r > 1e-4 {
                    cmds.push(OverlayDrawCmd::Circle {
                        center,
                        radius: [r, r],
                        color: *color,
                        dashed: *dashed,
                        width_px: 1.5,
                    });
                }
            }
        }
        OverlayGuide::RadialRingBetween {
            center_handle,
            edge_handle,
            color,
            dashed,
        } => {
            if let (Some(Some(c)), Some(Some(e))) = (
                positions.get(*center_handle).copied(),
                positions.get(*edge_handle).copied(),
            ) {
                let r = (e[0] - c[0]).hypot(e[1] - c[1]);
                if r > 1e-4 {
                    cmds.push(OverlayDrawCmd::Circle {
                        center: c,
                        radius: [r, r],
                        color: *color,
                        dashed: *dashed,
                        width_px: 1.5,
                    });
                }
            }
        }
        OverlayGuide::Box {
            center_handle,
            size_param,
            size_scale,
            ellipse,
            color,
            dashed,
        } => {
            let Some(Some(center)) = positions.get(*center_handle).copied() else {
                return;
            };
            let Some((size, _, _)) = resolve_point_param(size_param, params, descriptors) else {
                return;
            };
            let hx = (size[0] as f32 * 0.5 * size_scale[0]).abs();
            let hy = (size[1] as f32 * 0.5 * size_scale[1]).abs();
            if hx <= 1e-4 && hy <= 1e-4 {
                return;
            }
            if *ellipse {
                cmds.push(OverlayDrawCmd::Circle {
                    center,
                    radius: [hx, hy],
                    color: *color,
                    dashed: *dashed,
                    width_px: 1.6,
                });
            } else {
                emit_rotated_rect(center, hx, hy, 0.0, *color, *dashed, cmds);
            }
        }
        OverlayGuide::BoxXY {
            center_handle,
            width_param,
            height_param,
            rotation_param,
            scale,
            ellipse,
            color,
            dashed,
        } => {
            let Some(Some(center)) = positions.get(*center_handle).copied() else {
                return;
            };
            let Some((w, _, _, _)) = resolve_double_param(width_param, params, descriptors) else {
                return;
            };
            let Some((h, _, _, _)) = resolve_double_param(height_param, params, descriptors) else {
                return;
            };
            let rot_deg = rotation_param
                .as_deref()
                .and_then(|r| resolve_double_param(r, params, descriptors))
                .map_or(0.0_f32, |(v, _, _, _)| v as f32);
            let hx = (w as f32 * 0.5 * scale[0]).abs();
            let hy = (h as f32 * 0.5 * scale[1]).abs();
            if hx <= 1e-4 && hy <= 1e-4 {
                return;
            }
            if *ellipse && rot_deg.abs() <= 1e-3 {
                cmds.push(OverlayDrawCmd::Circle {
                    center,
                    radius: [hx, hy],
                    color: *color,
                    dashed: *dashed,
                    width_px: 1.6,
                });
            } else if *ellipse {
                emit_rotated_ellipse(center, hx, hy, rot_deg, *color, *dashed, cmds);
            } else {
                emit_rotated_rect(center, hx, hy, rot_deg, *color, *dashed, cmds);
            }
        }
        OverlayGuide::SpanLine {
            anchor_handle,
            anchor_fallback,
            angle_param,
            angle_offset_deg,
            half_length,
            color,
            dashed,
        } => {
            let anchor = anchor_handle
                .and_then(|idx| positions.get(idx).copied().flatten())
                .unwrap_or(*anchor_fallback);
            let base_deg = angle_param
                .as_deref()
                .and_then(|a| resolve_double_param(a, params, descriptors))
                .map_or(0.0_f32, |(v, _, _, _)| v as f32);
            let rad = (base_deg + *angle_offset_deg).to_radians();
            let dx = rad.cos() * (*half_length);
            let dy = rad.sin() * (*half_length);
            cmds.push(OverlayDrawCmd::Line {
                a: [anchor[0] - dx, anchor[1] - dy],
                b: [anchor[0] + dx, anchor[1] + dy],
                color: *color,
                dashed: *dashed,
                width_px: 1.6,
            });
        }
        OverlayGuide::HorizontalRule {
            y_param,
            color,
            dashed,
        } => {
            if let Some((val, _, _, _)) = resolve_double_param(y_param, params, descriptors) {
                let y = val as f32;
                cmds.push(OverlayDrawCmd::Line {
                    a: [0.0, y],
                    b: [1.0, y],
                    color: *color,
                    dashed: *dashed,
                    width_px: 1.6,
                });
            }
        }
        OverlayGuide::VerticalRule {
            x_param,
            angle_param,
            color,
            dashed,
        } => {
            if let Some((val, _, _, _)) = resolve_double_param(x_param, params, descriptors) {
                let x = val as f32;
                let angle_deg = angle_param
                    .as_deref()
                    .and_then(|a| resolve_double_param(a, params, descriptors))
                    .map_or(0.0_f32, |(v, _, _, _)| v as f32);
                // Angle=0 is a vertical divider line (tangent points along +Y = 90 deg).
                let rad = (angle_deg + 90.0).to_radians();
                let dx = rad.cos() * 0.75;
                let dy = rad.sin() * 0.75;
                cmds.push(OverlayDrawCmd::Line {
                    a: [x - dx, 0.5 - dy],
                    b: [x + dx, 0.5 + dy],
                    color: *color,
                    dashed: *dashed,
                    width_px: 1.75,
                });
            }
        }
    }
}

fn emit_rotated_rect(
    center: [f32; 2],
    hx: f32,
    hy: f32,
    rot_deg: f32,
    color: [f32; 4],
    dashed: bool,
    cmds: &mut Vec<OverlayDrawCmd>,
) {
    let (s, c) = rot_deg.to_radians().sin_cos();
    let corner = |lx: f32, ly: f32| -> [f32; 2] {
        [center[0] + lx * c - ly * s, center[1] + lx * s + ly * c]
    };
    let pts = [
        corner(-hx, -hy),
        corner(hx, -hy),
        corner(hx, hy),
        corner(-hx, hy),
    ];
    for i in 0..4 {
        if let (Some(&a), Some(&b)) = (pts.get(i), pts.get((i + 1) % 4)) {
            cmds.push(OverlayDrawCmd::Line {
                a,
                b,
                color,
                dashed,
                width_px: 1.6,
            });
        }
    }
}

fn emit_rotated_ellipse(
    center: [f32; 2],
    hx: f32,
    hy: f32,
    rot_deg: f32,
    color: [f32; 4],
    dashed: bool,
    cmds: &mut Vec<OverlayDrawCmd>,
) {
    let (s, c) = rot_deg.to_radians().sin_cos();
    let steps = 28usize;
    for i in 0..steps {
        if dashed && i % 2 == 1 {
            continue;
        }
        let a0 = (i as f32) * TAU / (steps as f32);
        let a1 = ((i + 1) as f32) * TAU / (steps as f32);
        let lx0 = a0.cos() * hx;
        let ly0 = a0.sin() * hy;
        let lx1 = a1.cos() * hx;
        let ly1 = a1.sin() * hy;
        cmds.push(OverlayDrawCmd::Line {
            a: [center[0] + lx0 * c - ly0 * s, center[1] + lx0 * s + ly0 * c],
            b: [center[0] + lx1 * c - ly1 * s, center[1] + lx1 * s + ly1 * c],
            color,
            dashed: false,
            width_px: 1.6,
        });
    }
}

/// Generates unit-circle ring vertices (`N = 16`) for crisp handle rendering in GL or 2D canvases.
#[must_use]
pub fn unit_ring_points() -> [[f32; 2]; 16] {
    let mut pts = [[0.0_f32; 2]; 16];
    for (i, slot) in pts.iter_mut().enumerate() {
        let ang = (i as f32) * TAU / 16.0;
        *slot = [ang.cos(), ang.sin()];
    }
    pts
}

/// Generates higher-resolution unit-circle vertices (`N = 36`) for smooth overlay guide circles.
#[must_use]
pub fn guide_ring_points() -> [[f32; 2]; 36] {
    let mut pts = [[0.0_f32; 2]; 36];
    for (i, slot) in pts.iter_mut().enumerate() {
        let ang = (i as f32) * TAU / 36.0;
        *slot = [ang.cos(), ang.sin()];
    }
    pts
}

/// Computes normalized hit radius `[rx, ry]` from pixel size and viewport RoD dimensions.
#[must_use]
pub fn pixel_radius_to_uv(radius_px: f64, pixel_scale: [f64; 2], rod: RectD) -> [f64; 2] {
    let sx = pixel_scale[0].abs().max(0.25);
    let sy = pixel_scale[1].abs().max(0.25);
    let r = radius_px.abs().max(4.0);
    [
        safe_div_f64(r * sx, rod.width(), 0.025).clamp(0.008, 0.25),
        safe_div_f64(r * sy, rod.height(), 0.025).clamp(0.008, 0.25),
    ]
}

/// Clamps and blends a dashed line into sub-segments `(a, b)` for renderers without stipple support.
#[must_use]
pub fn subdivide_dashed_segment(
    a: [f32; 2],
    b: [f32; 2],
    dash_count: usize,
) -> Vec<([f32; 2], [f32; 2])> {
    let n = dash_count.clamp(1, 32);
    let mut out = Vec::with_capacity(n);
    let step = safe_div_f32(1.0, n as f32, 1.0);
    for i in 0..n {
        let t0 = (i as f32) * step;
        let t1 = (t0 + step * 0.58).min(1.0);
        out.push((
            [a[0] + (b[0] - a[0]) * t0, a[1] + (b[1] - a[1]) * t0],
            [a[0] + (b[0] - a[0]) * t1, a[1] + (b[1] - a[1]) * t1],
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overlay_session_hits_drags_clamps_and_emits_geometry() {
        let descs = vec![
            ParamDescriptor::point2d("a", "Start", "Start", [0.2, 0.3], [0.0, 0.0], [1.0, 1.0]),
            ParamDescriptor::point2d("b", "End", "End", [0.8, 0.7], [0.0, 0.0], [1.0, 1.0]),
        ];
        let mut params = ParamSet::defaults_from(&descs);
        let spec = OverlaySpec::segment(
            OverlayHandle::new("a", "Start"),
            OverlayHandle::new("b", "End"),
            [1.0, 0.2, 0.8, 1.0],
            true,
        );

        let mut session = OverlaySession::new();
        let hit_r = [0.03, 0.03];

        // Miss far away.
        assert!(!session.pen_down([0.5, 0.5], &spec, &params, &descs, hit_r));
        assert_eq!(session.active(), None);

        // Hit handle `a` slightly off-center and drag toward (0.4, 0.6).
        assert!(session.pen_down([0.21, 0.31], &spec, &params, &descs, hit_r));
        assert_eq!(session.active(), Some(0));

        let moved = session.pen_motion([0.41, 0.61], &spec, &params, &descs, hit_r);
        match moved {
            OverlayMotionResult::Updated { updates, .. } => {
                assert_eq!(updates.len(), 1);
                assert_eq!(updates[0].param_name, "a");
                let ParamValue::Point2D(value) = updates[0].value else {
                    panic!("expected Point2D");
                };
                assert!((value[0] - 0.4).abs() < 1e-6);
                assert!((value[1] - 0.6).abs() < 1e-6);
                params.insert("a", ParamValue::Point2D(value));
            }
            other => panic!("expected Updated, got {other:?}"),
        }

        // Clamping beyond [0, 1] stays within descriptor bounds.
        let clamped = session.pen_motion([2.5, -1.0], &spec, &params, &descs, hit_r);
        match clamped {
            OverlayMotionResult::Updated { updates, .. } => {
                assert_eq!(
                    updates[0],
                    OverlayParamUpdate {
                        param_name: "a".to_owned(),
                        value: ParamValue::Point2D([1.0, 0.0]),
                    }
                );
            }
            other => panic!("expected Updated, got {other:?}"),
        }

        assert!(session.pen_up());
        assert_eq!(session.active(), None);

        let cmds = session.build_draw_commands(&spec, &params, &descs);
        assert_eq!(cmds.len(), 3); // 1 segment + 2 handles
    }

    #[test]
    fn radius_angle_and_shift_snap_bindings_work_end_to_end() {
        let descs = vec![
            ParamDescriptor::point2d(
                "center",
                "Center",
                "Center",
                [0.5, 0.5],
                [0.0, 0.0],
                [1.0, 1.0],
            ),
            ParamDescriptor::double("radius", "Radius", "Radius", 0.25, 0.05, 0.8),
            ParamDescriptor::double("angle_deg", "Angle", "Angle", 0.0, -180.0, 180.0),
        ];
        let mut params = ParamSet::defaults_from(&descs);
        let spec = OverlaySpec::new(
            vec![
                OverlayHandle::new("center", "Center"),
                OverlayHandle::radius("radius", "Radius", Some("center"), [0.5, 0.5], 0.0, 1.0),
                OverlayHandle::angle("angle_deg", "Angle", Some("center"), [0.5, 0.5], 0.16, 0.0),
            ],
            Vec::new(),
            vec![OverlayGuide::Circle {
                center_handle: Some(0),
                center_fallback: [0.5, 0.5],
                radius_param: "radius".to_owned(),
                radius_scale: 1.0,
                color: [1.0, 0.8, 0.2, 0.8],
                dashed: true,
            }],
        );

        assert_eq!(
            spec.slave_param_names(),
            vec!["center", "radius", "angle_deg"]
        );

        let mut session = OverlaySession::new();
        let hit_r = [0.03, 0.03];

        // Grab radius handle at (0.75, 0.50) and drag out to (0.92, 0.50) -> radius ~ 0.42.
        assert!(session.pen_down([0.75, 0.50], &spec, &params, &descs, hit_r));
        assert_eq!(session.active(), Some(1));
        if let OverlayMotionResult::Updated { updates, .. } =
            session.pen_motion([0.92, 0.50], &spec, &params, &descs, hit_r)
        {
            assert_eq!(updates[0].param_name, "radius");
            let ParamValue::Double(r) = updates[0].value else {
                panic!("expected Double");
            };
            assert!((r - 0.42).abs() < 1e-6, "r={r}");
            params.insert("radius", ParamValue::Double(r));
        } else {
            panic!("expected Updated for radius drag");
        }
        assert!(session.pen_up());

        // Grab angle handle at (0.66, 0.50) and drag to ~41 deg with Shift -> snaps to 45.0 deg!
        assert!(session.pen_down([0.66, 0.50], &spec, &params, &descs, hit_r));
        assert_eq!(session.active(), Some(2));
        let target = [
            0.5 + 0.16 * 41.0_f64.to_radians().cos(),
            0.5 + 0.16 * 41.0_f64.to_radians().sin(),
        ];
        let shift_mods = OverlayModifiers {
            shift: true,
            alt: false,
            ctrl: false,
        };
        if let OverlayMotionResult::Updated { updates, readout } =
            session.pen_motion_with_modifiers(target, &spec, &params, &descs, hit_r, shift_mods)
        {
            assert_eq!(updates[0].param_name, "angle_deg");
            let ParamValue::Double(deg) = updates[0].value else {
                panic!("expected Double");
            };
            assert!((deg - 45.0).abs() < 1e-6, "deg={deg}");
            assert_eq!(readout, "45.0°");
        } else {
            panic!("expected Updated for angle drag");
        }
        assert!(session.pen_up());

        // Verify Circle guide + arm lines + handles are emitted.
        let cmds = session.build_draw_commands(&spec, &params, &descs);
        assert!(
            cmds.iter()
                .any(|c| matches!(c, OverlayDrawCmd::Circle { .. }))
        );
    }

    #[test]
    fn group_move_and_reset_handle_work_atomically() {
        let descs = vec![
            ParamDescriptor::point2d("p1", "P1", "P1", [0.2, 0.2], [0.0, 0.0], [1.0, 1.0]),
            ParamDescriptor::point2d("p2", "P2", "P2", [0.6, 0.2], [0.0, 0.0], [1.0, 1.0]),
            ParamDescriptor::point2d("p3", "P3", "P3", [0.6, 0.6], [0.0, 0.0], [1.0, 1.0]),
            ParamDescriptor::point2d("p4", "P4", "P4", [0.2, 0.6], [0.0, 0.0], [1.0, 1.0]),
        ];
        let mut params = ParamSet::defaults_from(&descs);
        let spec = OverlaySpec::polygon(
            vec![
                OverlayHandle::new("p1", "P1"),
                OverlayHandle::new("p2", "P2"),
                OverlayHandle::new("p3", "P3"),
                OverlayHandle::new("p4", "P4"),
            ],
            [0.2, 0.9, 0.4, 1.0],
        )
        .with_group_move("Move Quad");

        let mut session = OverlaySession::new();
        let hit_r = [0.03, 0.03];

        // Centroid is at (0.4, 0.4). Drag by (+0.15, +0.10).
        assert!(session.pen_down([0.4, 0.4], &spec, &params, &descs, hit_r));
        assert_eq!(session.active(), Some(4));
        if let OverlayMotionResult::Updated { updates, .. } =
            session.pen_motion([0.55, 0.50], &spec, &params, &descs, hit_r)
        {
            assert_eq!(updates.len(), 4);
            for u in updates {
                params.insert(u.param_name, u.value);
            }
        } else {
            panic!("expected Updated for group drag");
        }
        assert!(session.pen_up());
        let moved_p1 = params.get_point2d("p1", [0.2, 0.2], [0.0, 0.0], [1.0, 1.0]);
        assert!((f64::from(moved_p1[0]) - 0.35).abs() < 1e-5);
        assert!((f64::from(moved_p1[1]) - 0.30).abs() < 1e-5);

        // Reset via GroupMove handle at new centroid (0.55, 0.50) restores all 4 points.
        let (label, resets) = session
            .reset_handle_at([0.55, 0.50], &spec, &params, &descs, hit_r)
            .expect("group reset must hit");
        assert_eq!(label, "Move Quad");
        assert_eq!(resets.len(), 4);
        assert_eq!(resets[0].value, ParamValue::Point2D([0.2, 0.2]));
    }

    #[test]
    fn box_corner_and_line_handles_survive_nan_and_drag_accurately() {
        let descs = vec![
            ParamDescriptor::point2d(
                "center",
                "Center",
                "Center",
                [0.5, 0.5],
                [0.0, 0.0],
                [1.0, 1.0],
            ),
            ParamDescriptor::point2d("size", "Size", "Size", [0.2, 0.3], [0.0, 0.0], [1.0, 1.0]),
            ParamDescriptor::double("floor_y", "Floor", "Floor", 0.2, 0.0, 0.85),
        ];
        let params = ParamSet::defaults_from(&descs);
        let spec = OverlaySpec::new(
            vec![
                OverlayHandle::new("center", "Center"),
                OverlayHandle::box_corner("size", "Resize", "center", true, [1.0, 1.0]),
                OverlayHandle::horizontal_line("floor_y", "Floor Height", 0.85),
            ],
            Vec::new(),
            vec![
                OverlayGuide::Box {
                    center_handle: 0,
                    size_param: "size".to_owned(),
                    size_scale: [1.0, 1.0],
                    ellipse: false,
                    color: [1.0, 0.8, 0.2, 0.8],
                    dashed: false,
                },
                OverlayGuide::HorizontalRule {
                    y_param: "floor_y".to_owned(),
                    color: [1.0, 0.6, 0.2, 0.8],
                    dashed: true,
                },
            ],
        );

        let mut session = OverlaySession::new();
        let hit_r = [0.03, 0.03];

        // Hostile NaN input never panics.
        assert!(!session.pen_down([f64::NAN, f64::INFINITY], &spec, &params, &descs, hit_r));
        assert_eq!(
            session.pen_motion([f64::NAN, 0.5], &spec, &params, &descs, hit_r),
            OverlayMotionResult::NoChange
        );

        // Box corner sits at center + size/2 = (0.60, 0.65). Drag to (0.70, 0.80) -> size (0.40, 0.60).
        assert!(session.pen_down([0.60, 0.65], &spec, &params, &descs, hit_r));
        if let OverlayMotionResult::Updated { updates, .. } =
            session.pen_motion([0.70, 0.80], &spec, &params, &descs, hit_r)
        {
            assert_eq!(updates[0].param_name, "size");
            let ParamValue::Point2D(s) = updates[0].value else {
                panic!("expected Point2D");
            };
            assert!((s[0] - 0.40).abs() < 1e-6, "w={}", s[0]);
            assert!((s[1] - 0.60).abs() < 1e-6, "h={}", s[1]);
        } else {
            panic!("expected Updated");
        }
        assert!(session.pen_up());

        // Horizontal line handle sits at (0.85, 0.20). Drag vertically to (0.10, 0.45) -> floor_y = 0.45.
        assert!(session.pen_down([0.85, 0.20], &spec, &params, &descs, hit_r));
        if let OverlayMotionResult::Updated { updates, .. } =
            session.pen_motion([0.10, 0.45], &spec, &params, &descs, hit_r)
        {
            assert_eq!(updates[0].param_name, "floor_y");
            let ParamValue::Double(y) = updates[0].value else {
                panic!("expected Double");
            };
            assert!((y - 0.45).abs() < 1e-6, "y={y}");
        } else {
            panic!("expected Updated");
        }
        assert!(session.pen_up());
    }
}
