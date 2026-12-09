//! Declarative viewport interaction handles and pure-Rust drag state machine.
//!
//! Shared between:
//! - **Level 1 (In-NLE OpenFX 1.4 Viewport Overlays):** drives `OfxInteractSuiteV1`
//!   so users can drag control points, corner pins, wires, polygons, and travel routes
//!   directly inside any OpenFX host monitor without leaving the timeline.
//! - **Level 2 (`bulldog_studio` Native Interactive Canvas):** renders the exact same
//!   handles and segments over live previews inside the standalone studio window.

use core::f32::consts::TAU;

use crate::math::{RectD, safe_clamp_f32, safe_clamp_f64, safe_div_f32, safe_div_f64};
use crate::param::{ParamDescriptor, ParamKind, ParamSet};

/// Visual shape rendered for an interactive viewport handle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HandleShape {
    Circle,
    Diamond,
    Crosshair,
    Square,
}

/// Interactive draggable handle bound to an effect's [`ParamKind::Point2D`] parameter.
#[derive(Debug, Clone, PartialEq)]
pub struct OverlayHandle {
    /// Exact parameter name in [`EffectDescriptor::params`].
    pub param_name: String,
    /// Short display label shown on hover.
    pub label: String,
    /// Linear RGBA color `[r, g, b, a]`.
    pub color: [f32; 4],
    /// Visual handle glyph shape.
    pub shape: HandleShape,
    /// Screen-space hit/draw radius in pixels (default `8.0`).
    pub radius_px: f32,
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
}

/// Visual guide line connecting two handles in an [`OverlaySpec`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct OverlaySegment {
    pub from_handle: usize,
    pub to_handle: usize,
    pub color: [f32; 4],
    pub dashed: bool,
}

/// Complete declarative viewport overlay geometry for a plugin instance.
#[derive(Debug, Clone, PartialEq)]
pub struct OverlaySpec {
    pub handles: Vec<OverlayHandle>,
    pub segments: Vec<OverlaySegment>,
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
                closed_loop: false,
            })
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
            closed_loop: true,
        }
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
    Handle {
        pos: [f32; 2],
        radius_px: f32,
        color: [f32; 4],
        shape: HandleShape,
        hovered: bool,
        active: bool,
    },
}

/// Result of processing a pointer move event in [`OverlaySession`].
#[derive(Debug, Clone, PartialEq)]
pub enum OverlayMotionResult {
    /// Active drag moved a bound `Point2D` parameter to `value`.
    Dragged { param_name: String, value: [f64; 2] },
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

/// Evaluates the current normalized `[u, v]` position of `param_name` from `params` + `descriptors`.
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

/// Pure-Rust interactive drag and hover state machine for viewport handles.
#[derive(Debug, Default, Clone)]
pub struct OverlaySession {
    hovered: Option<usize>,
    active: Option<usize>,
    drag_offset: [f64; 2],
}

impl OverlaySession {
    /// Creates a fresh idle overlay session.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            hovered: None,
            active: None,
            drag_offset: [0.0, 0.0],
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
        let mut best_d2 = 1.0_f64;

        for (idx, handle) in spec.handles.iter().enumerate() {
            let Some((pos, _, _)) = resolve_point_param(&handle.param_name, params, descriptors)
            else {
                continue;
            };
            let dx = (norm_pos[0] - pos[0]) / rx;
            let dy = (norm_pos[1] - pos[1]) / ry;
            let d2 = dx * dx + dy * dy;
            if d2 <= best_d2 {
                best_d2 = d2;
                best_idx = Some(idx);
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
        if let Some(idx) = Self::hit_test(norm_pos, spec, params, descriptors, hit_radius_uv) {
            if let Some(handle) = spec.handles.get(idx) {
                if let Some((pos, _, _)) =
                    resolve_point_param(&handle.param_name, params, descriptors)
                {
                    self.active = Some(idx);
                    self.hovered = Some(idx);
                    self.drag_offset = [pos[0] - norm_pos[0], pos[1] - norm_pos[1]];
                    return true;
                }
            }
        }
        self.active = None;
        false
    }

    /// Handles pointer movement at `norm_pos`, returning drag updates or hover changes.
    pub fn pen_motion(
        &mut self,
        norm_pos: [f64; 2],
        spec: &OverlaySpec,
        params: &ParamSet,
        descriptors: &[ParamDescriptor],
        hit_radius_uv: [f64; 2],
    ) -> OverlayMotionResult {
        if !norm_pos[0].is_finite() || !norm_pos[1].is_finite() {
            return OverlayMotionResult::NoChange;
        }
        if let Some(active_idx) = self.active {
            if let Some(handle) = spec.handles.get(active_idx) {
                if let Some((_, min, max)) =
                    resolve_point_param(&handle.param_name, params, descriptors)
                {
                    let nx = safe_clamp_f64(norm_pos[0] + self.drag_offset[0], min[0], max[0]);
                    let ny = safe_clamp_f64(norm_pos[1] + self.drag_offset[1], min[1], max[1]);
                    return OverlayMotionResult::Dragged {
                        param_name: handle.param_name.clone(),
                        value: [nx, ny],
                    };
                }
            }
            self.active = None;
        }

        let new_hover = Self::hit_test(norm_pos, spec, params, descriptors, hit_radius_uv);
        if new_hover != self.hovered {
            self.hovered = new_hover;
            OverlayMotionResult::HoverChanged
        } else {
            OverlayMotionResult::NoChange
        }
    }

    /// Handles pointer release. Returns `true` if a drag was active and ended.
    pub fn pen_up(&mut self) -> bool {
        self.active.take().is_some()
    }

    /// Clears hover and active drag state when the viewport loses focus.
    pub fn lose_focus(&mut self) -> bool {
        let changed = self.active.is_some() || self.hovered.is_some();
        self.active = None;
        self.hovered = None;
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
            let pos = resolve_point_param(&handle.param_name, params, descriptors)
                .map(|(p, _, _)| [p[0] as f32, p[1] as f32]);
            positions.push(pos);
        }

        let mut cmds = Vec::with_capacity(spec.segments.len() + spec.handles.len());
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
    use crate::param::ParamValue;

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
            OverlayMotionResult::Dragged { param_name, value } => {
                assert_eq!(param_name, "a");
                assert!((value[0] - 0.4).abs() < 1e-6);
                assert!((value[1] - 0.6).abs() < 1e-6);
                params.insert("a", ParamValue::Point2D(value));
            }
            other => panic!("expected Dragged, got {other:?}"),
        }

        // Clamping beyond [0, 1] stays within descriptor bounds.
        let clamped = session.pen_motion([2.5, -1.0], &spec, &params, &descs, hit_r);
        assert_eq!(
            clamped,
            OverlayMotionResult::Dragged {
                param_name: "a".to_owned(),
                value: [1.0, 0.0],
            }
        );

        assert!(session.pen_up());
        assert_eq!(session.active(), None);

        let cmds = session.build_draw_commands(&spec, &params, &descs);
        assert_eq!(cmds.len(), 3); // 1 segment + 2 handles
    }
}
