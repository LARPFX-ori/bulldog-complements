//! **Bulldog TrackerMan** — Planar tracking, projective transforms, stabilization, and surface inserts.

#![deny(
    unsafe_code,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::unimplemented,
    clippy::todo,
    clippy::unreachable
)]

pub mod clean_plate_fill;
pub mod clone_patch;
pub mod planar_tracker;
pub mod poly_matte;
pub mod rolling_shutter;
pub mod surface_stabilize;
pub mod wire_erase;
pub use clean_plate_fill::{CLEAN_PLATE_FILL_ID, CleanPlateFillEffect};
pub use clone_patch::{CLONE_PATCH_ID, ClonePatchEffect};
pub use planar_tracker::{PLANAR_TRACKER_ID, PlanarTrackerEffect, estimate_planar_homography};
pub use poly_matte::{POLY_MATTE_ID, PolyMatteEffect};
pub use rolling_shutter::{ROLLING_SHUTTER_ID, RollingShutterEffect};
pub use surface_stabilize::{SURFACE_STABILIZE_ID, SurfaceStabilizeEffect};
pub use wire_erase::{WIRE_ERASE_ID, WireEraseEffect};

use bulldog_core::{
    BufferPool, CoreError, CoreResult, EffectContext, EffectDescriptor, EffectPlugin, HandleShape,
    IdentityClip, LinearFrame, OverlayGuide, OverlayHandle, OverlaySegment, OverlaySpec,
    ParamDescriptor, ParamSet, RenderContext, RenderInputs, Rgba32F, render_rows_parallel,
    safe_clamp_f32, safe_div_f32, sanitize_f32,
};

/// OpenFX identifier for the TrackerMan Planar Transform effect.
pub const PLANAR_TRANSFORM_ID: &str = "br.com.bulldog.complements.tracker_man.planar_transform";

/// Resolution-independent planar affine + projective tilt transform with bilinear sampling.
#[derive(Debug, Default)]
pub struct PlanarTransformEffect;

impl EffectPlugin for PlanarTransformEffect {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: PLANAR_TRANSFORM_ID.to_owned(),
            label: "Bulldog Planar Transform".to_owned(),
            grouping: "Bulldog TrackerMan".to_owned(),
            description: "Resolution-independent planar translation, scale, rotation, and perspective tilt warp.".to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params: vec![
                ParamDescriptor::point2d(
                    "center",
                    "Pivot Center",
                    "Normalized transform pivot point",
                    [0.5, 0.5],
                    [-1.0, -1.0],
                    [2.0, 2.0],
                ),
                ParamDescriptor::point2d(
                    "translate",
                    "Translate",
                    "Normalized horizontal and vertical offset",
                    [0.0, 0.0],
                    [-1.0, -1.0],
                    [1.0, 1.0],
                ),
                ParamDescriptor::double(
                    "scale",
                    "Scale",
                    "Uniform planar scale factor",
                    1.0,
                    0.05,
                    8.0,
                ),
                ParamDescriptor::double(
                    "rotation_deg",
                    "Rotation",
                    "Planar rotation angle in degrees",
                    0.0,
                    -360.0,
                    360.0,
                ),
                ParamDescriptor::double(
                    "tilt_x",
                    "Perspective Tilt X",
                    "Horizontal projective keystone tilt",
                    0.0,
                    -0.6,
                    0.6,
                ),
                ParamDescriptor::double(
                    "tilt_y",
                    "Perspective Tilt Y",
                    "Vertical projective keystone tilt",
                    0.0,
                    -0.6,
                    0.6,
                ),
            ],
        }
    }

    fn overlay_spec(&self, _params: &ParamSet) -> Option<OverlaySpec> {
        Some(OverlaySpec::new(
            vec![
                OverlayHandle::new("center", "Pivot")
                    .with_shape(HandleShape::Crosshair)
                    .with_color([0.15, 0.90, 1.0, 1.0]),
                OverlayHandle::offset2d("translate", "Translate", Some("center"), [0.5, 0.5], 1.0)
                    .with_color([0.25, 0.95, 0.55, 1.0]),
                OverlayHandle::angle(
                    "rotation_deg",
                    "Rotate",
                    Some("center"),
                    [0.5, 0.5],
                    0.18,
                    0.0,
                )
                .with_color([0.45, 0.92, 1.0, 1.0]),
                OverlayHandle::radius("scale", "Scale", Some("center"), [0.5, 0.5], 90.0, 0.20)
                    .with_color([1.0, 0.78, 0.22, 1.0]),
            ],
            Vec::new(),
            vec![OverlayGuide::Circle {
                center_handle: Some(0),
                center_fallback: [0.5, 0.5],
                radius_param: "scale".to_owned(),
                radius_scale: 0.20,
                color: [1.0, 0.78, 0.22, 0.65],
                dashed: true,
            }],
        ))
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        let [tx, ty] = params.get_point2d("translate", [0.0, 0.0], [-1.0, -1.0], [1.0, 1.0]);
        let scale = params.get_double("scale", 1.0, 0.05, 8.0);
        let rot = params.get_double("rotation_deg", 0.0, -360.0, 360.0);
        let tilt_x = params.get_double("tilt_x", 0.0, -0.6, 0.6);
        let tilt_y = params.get_double("tilt_y", 0.0, -0.6, 0.6);

        if tx.abs() <= 1e-6
            && ty.abs() <= 1e-6
            && (scale - 1.0).abs() <= 1e-6
            && rot.abs() <= 1e-6
            && tilt_x.abs() <= 1e-6
            && tilt_y.abs() <= 1e-6
        {
            Some(IdentityClip::Source)
        } else {
            None
        }
    }

    fn render(
        &self,
        inputs: &RenderInputs<'_>,
        output: &mut LinearFrame,
        params: &ParamSet,
        ctx: &RenderContext<'_>,
        _pool: &mut BufferPool,
    ) -> CoreResult<()> {
        let Some(src) = inputs.source else {
            return Err(CoreError::MissingInputClip("Source"));
        };
        let [cx, cy] = params.get_point2d("center", [0.5, 0.5], [-1.0, -1.0], [2.0, 2.0]);
        let [tx, ty] = params.get_point2d("translate", [0.0, 0.0], [-1.0, -1.0], [1.0, 1.0]);
        let scale = params.get_double("scale", 1.0, 0.05, 8.0) as f32;
        let rot_rad = (params.get_double("rotation_deg", 0.0, -360.0, 360.0) as f32).to_radians();
        let tilt_x = params.get_double("tilt_x", 0.0, -0.6, 0.6) as f32;
        let tilt_y = params.get_double("tilt_y", 0.0, -0.6, 0.6) as f32;

        let width = output.width();
        let height = output.height();
        let inv_w = safe_div_f32(1.0, width as f32, 1.0);
        let inv_h = safe_div_f32(1.0, height as f32, 1.0);
        let aspect = safe_div_f32(width as f32, height as f32, 1.0);
        let inv_aspect = safe_div_f32(1.0, aspect, 1.0);
        let inv_scale = safe_div_f32(1.0, scale, 1.0);
        let (sin_r, cos_r) = (-rot_rad).sin_cos();

        render_rows_parallel(output, ctx.abort, |y, out_row| {
            let v = (y as f32 + 0.5) * inv_h;
            for (x, out_px) in out_row.iter_mut().enumerate() {
                let u = (x as f32 + 0.5) * inv_w;
                let dx = (u - cx - tx) * aspect;
                let dy = v - cy - ty;

                // Inverse projective divisor
                let w_proj = 1.0 + dx * tilt_x + dy * tilt_y;
                if w_proj <= 1e-4 {
                    *out_px = Rgba32F::TRANSPARENT;
                    continue;
                }
                let px = (dx / w_proj) * inv_scale;
                let py = (dy / w_proj) * inv_scale;

                let rx = px * cos_r - py * sin_r;
                let ry = px * sin_r + py * cos_r;

                let src_u = rx * inv_aspect + cx;
                let src_v = ry + cy;
                *out_px = src.sample_bilinear(src_u, src_v, false);
            }
        })
    }
}

/// OpenFX identifier for the TrackerMan Lens Undistort effect.
pub const LENS_UNDISTORT_ID: &str = "br.com.bulldog.complements.tracker_man.lens_undistort";

const LENS_EDGE_MODES: [&str; 3] = ["Transparent", "Clamp", "Mirror"];

#[inline]
fn mirror_unit(t: f32) -> f32 {
    let clean = sanitize_f32(t, 0.5);
    let m = clean.rem_euclid(2.0);
    safe_clamp_f32(if m > 1.0 { 2.0 - m } else { m }, 0.0, 1.0)
}

/// Radial Brown-Conrady lens distortion/undistortion warp in diagonal-normalized coordinates.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RadialLensModel {
    k1: f32,
    k2: f32,
    inv_zoom: f32,
    center: [f32; 2],
    edge_mode: usize,
}

impl RadialLensModel {
    /// Reads lens warp coefficients from effect parameters.
    #[must_use]
    pub fn from_params(params: &ParamSet) -> Self {
        let zoom = params.get_double("zoom", 1.0, 0.25, 4.0) as f32;
        Self {
            k1: params.get_double("k1", 0.0, -1.0, 1.0) as f32,
            k2: params.get_double("k2", 0.0, -1.0, 1.0) as f32,
            inv_zoom: safe_div_f32(1.0, zoom, 1.0),
            center: params.get_point2d("center", [0.5, 0.5], [0.0, 0.0], [1.0, 1.0]),
            edge_mode: params.get_choice("edge_mode", 0, LENS_EDGE_MODES.len()),
        }
    }

    /// Returns `true` when the lens model is an exact identity transform.
    #[must_use]
    pub fn is_neutral(&self) -> bool {
        self.k1.abs() <= 1e-6 && self.k2.abs() <= 1e-6 && (self.inv_zoom - 1.0).abs() <= 1e-6
    }

    /// Maps an output UV `(u, v)` to raw source UV before edge handling.
    #[inline]
    #[must_use]
    pub fn map_uv(&self, u: f32, v: f32, aspect: f32) -> (f32, f32) {
        let aspect = if aspect.is_finite() && aspect > 1e-4 {
            aspect
        } else {
            1.0
        };
        let half_diag = (0.25 * aspect * aspect + 0.25).sqrt();
        let inv_diag = safe_div_f32(1.0, half_diag, 1.0);
        let dx = (sanitize_f32(u, self.center[0]) - self.center[0]) * aspect * inv_diag;
        let dy = (sanitize_f32(v, self.center[1]) - self.center[1]) * inv_diag;
        let r2 = dx * dx + dy * dy;
        let scale = (1.0 + self.k1 * r2 + self.k2 * r2 * r2) * self.inv_zoom;
        let su = self.center[0] + safe_div_f32(dx * scale * half_diag, aspect, 0.0);
        let sv = self.center[1] + dy * scale * half_diag;
        (su, sv)
    }

    /// Samples `src` through the radial lens model using the configured edge fill.
    #[inline]
    #[must_use]
    pub fn sample(&self, src: &LinearFrame, u: f32, v: f32, aspect: f32) -> Rgba32F {
        let (su, sv) = self.map_uv(u, v, aspect);
        match self.edge_mode {
            1 => src.sample_bilinear(su, sv, true),
            2 => src.sample_bilinear(mirror_unit(su), mirror_unit(sv), true),
            _ => src.sample_bilinear(su, sv, false),
        }
    }
}

/// Resolution-independent radial Brown-Conrady lens distortion and undistortion warp.
#[derive(Debug, Default)]
pub struct LensUndistortEffect;

impl EffectPlugin for LensUndistortEffect {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: LENS_UNDISTORT_ID.to_owned(),
            label: "Bulldog Lens Undistort".to_owned(),
            grouping: "Bulldog TrackerMan".to_owned(),
            description: "Resolution-independent radial Brown-Conrady lens undistortion and barrel/pincushion warp with framing zoom.".to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params: vec![
                ParamDescriptor::double(
                    "k1",
                    "Radial K1",
                    "Primary quadratic Brown-Conrady coefficient (< 0 undistorts barrel, > 0 undistorts pincushion)",
                    0.0,
                    -1.0,
                    1.0,
                ),
                ParamDescriptor::double(
                    "k2",
                    "Radial K2",
                    "Secondary quartic radial coefficient for wide-angle corners",
                    0.0,
                    -1.0,
                    1.0,
                ),
                ParamDescriptor::double(
                    "zoom",
                    "Framing Zoom",
                    "Uniform post-warp zoom to crop empty borders",
                    1.0,
                    0.25,
                    4.0,
                ),
                ParamDescriptor::point2d(
                    "center",
                    "Optical Center",
                    "Normalized lens axis center",
                    [0.5, 0.5],
                    [0.0, 0.0],
                    [1.0, 1.0],
                ),
                ParamDescriptor::choice(
                    "edge_mode",
                    "Edge Mode",
                    "How pixels outside the source boundary are filled",
                    0,
                    &LENS_EDGE_MODES,
                ),
            ],
        }
    }

    fn overlay_spec(&self, _params: &ParamSet) -> Option<OverlaySpec> {
        Some(OverlaySpec::new(
            vec![
                OverlayHandle::new("center", "Optical Center")
                    .with_shape(HandleShape::Crosshair)
                    .with_color([0.15, 0.90, 1.0, 1.0]),
                OverlayHandle::radius(
                    "zoom",
                    "Framing Zoom",
                    Some("center"),
                    [0.5, 0.5],
                    0.0,
                    0.22,
                )
                .with_color([1.0, 0.76, 0.22, 1.0]),
            ],
            Vec::new(),
            vec![OverlayGuide::Circle {
                center_handle: Some(0),
                center_fallback: [0.5, 0.5],
                radius_param: "zoom".to_owned(),
                radius_scale: 0.22,
                color: [1.0, 0.76, 0.22, 0.70],
                dashed: true,
            }],
        ))
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        RadialLensModel::from_params(params)
            .is_neutral()
            .then_some(IdentityClip::Source)
    }

    fn render(
        &self,
        inputs: &RenderInputs<'_>,
        output: &mut LinearFrame,
        params: &ParamSet,
        ctx: &RenderContext<'_>,
        _pool: &mut BufferPool,
    ) -> CoreResult<()> {
        let Some(src) = inputs.source else {
            return Err(CoreError::MissingInputClip("Source"));
        };
        let model = RadialLensModel::from_params(params);
        let width = src.width();
        let height = src.height();
        output.resize_clear(width, height)?;
        if model.is_neutral() {
            return output.copy_from(src);
        }

        let max_x = width.saturating_sub(1) as f32;
        let max_y = height.saturating_sub(1) as f32;
        let aspect = safe_div_f32(width as f32, height as f32, 1.0);

        render_rows_parallel(output, ctx.abort, |y, out_row| {
            let v = safe_div_f32(y as f32, max_y, 0.5);
            for (x, o) in out_row.iter_mut().enumerate() {
                let u = safe_div_f32(x as f32, max_x, 0.5);
                *o = model.sample(src, u, v, aspect);
            }
        })
    }
}

/// OpenFX identifier for the TrackerMan Corner Insert effect.
pub const CORNER_INSERT_ID: &str = "br.com.bulldog.complements.tracker_man.corner_insert";

/// Exact 3x3 projective homography mapping normalized frame coordinates in `f64`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Homography {
    m: [[f64; 3]; 3],
}

impl Homography {
    /// Identity 3x3 projective transform.
    #[must_use]
    pub const fn identity() -> Self {
        Self {
            m: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
        }
    }

    /// Constructs a homography directly from a 3x3 row-major matrix.
    #[must_use]
    pub const fn from_matrix(m: [[f64; 3]; 3]) -> Self {
        Self { m }
    }

    /// Solves the projective homography mapping the unit square `[0, 1]^2` onto the
    /// quadrilateral `(bottom_left, bottom_right, top_right, top_left)`.
    #[must_use]
    pub fn unit_square_to_quad(
        p0: [f32; 2],
        p1: [f32; 2],
        p2: [f32; 2],
        p3: [f32; 2],
    ) -> Option<Self> {
        let (x0, y0) = (f64::from(p0[0]), f64::from(p0[1]));
        let (x1, y1) = (f64::from(p1[0]), f64::from(p1[1]));
        let (x2, y2) = (f64::from(p2[0]), f64::from(p2[1]));
        let (x3, y3) = (f64::from(p3[0]), f64::from(p3[1]));

        let dx1 = x1 - x2;
        let dy1 = y1 - y2;
        let dx2 = x3 - x2;
        let dy2 = y3 - y2;
        let sx = x0 - x1 + x2 - x3;
        let sy = y0 - y1 + y2 - y3;

        let det = dx1 * dy2 - dx2 * dy1;
        if !det.is_finite() || det.abs() <= 1e-10 {
            return None;
        }
        let g = (sx * dy2 - dx2 * sy) / det;
        let h = (dx1 * sy - sx * dy1) / det;
        let a = x1 - x0 + g * x1;
        let b = x3 - x0 + h * x3;
        let d = y1 - y0 + g * y1;
        let e = y3 - y0 + h * y3;

        let m = [[a, b, x0], [d, e, y0], [g, h, 1.0]];
        if m.iter().flatten().all(|v| v.is_finite()) {
            Some(Self { m })
        } else {
            None
        }
    }

    /// Computes the exact inverse homography via the 3x3 adjugate matrix.
    #[must_use]
    pub fn inverse(&self) -> Option<Self> {
        let [[a, b, c], [d, e, f], [g, h, i]] = self.m;
        let c00 = e * i - f * h;
        let c01 = c * h - b * i;
        let c02 = b * f - c * e;
        let c10 = f * g - d * i;
        let c11 = a * i - c * g;
        let c12 = c * d - a * f;
        let c20 = d * h - e * g;
        let c21 = b * g - a * h;
        let c22 = a * e - b * d;

        let det = a * c00 + b * c10 + c * c20;
        if !det.is_finite() || det.abs() <= 1e-10 {
            return None;
        }
        let inv_det = 1.0 / det;
        Some(Self {
            m: [
                [c00 * inv_det, c01 * inv_det, c02 * inv_det],
                [c10 * inv_det, c11 * inv_det, c12 * inv_det],
                [c20 * inv_det, c21 * inv_det, c22 * inv_det],
            ],
        })
    }

    /// Composes two homographies (`self` applied after `rhs`, i.e., `self * rhs`).
    #[must_use]
    pub fn compose(&self, rhs: &Self) -> Self {
        let mut out = [[0.0_f64; 3]; 3];
        for (row, a_row) in out.iter_mut().zip(self.m.iter()) {
            for (c, cell) in row.iter_mut().enumerate() {
                let mut sum = 0.0;
                for (k, &a_val) in a_row.iter().enumerate() {
                    let b_val = rhs.m.get(k).and_then(|r| r.get(c)).copied().unwrap_or(0.0);
                    sum += a_val * b_val;
                }
                *cell = sum;
            }
        }
        Self { m: out }
    }

    /// Evaluates the projective map at `(u, v)`, returning `None` behind the vanishing line.
    #[inline]
    #[must_use]
    pub fn map_point(&self, u: f32, v: f32) -> Option<(f32, f32)> {
        let uf = f64::from(u);
        let vf = f64::from(v);
        let w = self.m[2][0] * uf + self.m[2][1] * vf + self.m[2][2];
        if !w.is_finite() || w <= 1e-5 {
            return None;
        }
        let x = (self.m[0][0] * uf + self.m[0][1] * vf + self.m[0][2]) / w;
        let y = (self.m[1][0] * uf + self.m[1][1] * vf + self.m[1][2]) / w;
        if x.is_finite() && y.is_finite() {
            Some((x as f32, y as f32))
        } else {
            None
        }
    }
}

/// Four-corner projective surface insert and plane rectification warp.
#[derive(Debug, Default)]
pub struct CornerInsertEffect;

impl CornerInsertEffect {
    fn corners_are_identity(params: &ParamSet) -> bool {
        let bl = params.get_point2d("bottom_left", [0.0, 0.0], [-1.0, -1.0], [2.0, 2.0]);
        let br = params.get_point2d("bottom_right", [1.0, 0.0], [-1.0, -1.0], [2.0, 2.0]);
        let tl = params.get_point2d("top_left", [0.0, 1.0], [-1.0, -1.0], [2.0, 2.0]);
        let tr = params.get_point2d("top_right", [1.0, 1.0], [-1.0, -1.0], [2.0, 2.0]);
        let soft = params.get_double("edge_softness", 0.0, 0.0, 0.05);
        let close =
            |p: [f32; 2], q: [f32; 2]| (p[0] - q[0]).abs() <= 1e-6 && (p[1] - q[1]).abs() <= 1e-6;
        soft <= 1e-6
            && close(bl, [0.0, 0.0])
            && close(br, [1.0, 0.0])
            && close(tl, [0.0, 1.0])
            && close(tr, [1.0, 1.0])
    }
}

impl EffectPlugin for CornerInsertEffect {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: CORNER_INSERT_ID.to_owned(),
            label: "Bulldog Corner Insert".to_owned(),
            grouping: "Bulldog TrackerMan".to_owned(),
            description: "Exact 4-corner projective homography warp for planar surface inserts and perspective rectification.".to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params: vec![
                ParamDescriptor::point2d(
                    "bottom_left",
                    "Bottom Left",
                    "Normalized position of the bottom-left quadrilateral corner",
                    [0.0, 0.0],
                    [-1.0, -1.0],
                    [2.0, 2.0],
                ),
                ParamDescriptor::point2d(
                    "bottom_right",
                    "Bottom Right",
                    "Normalized position of the bottom-right quadrilateral corner",
                    [1.0, 0.0],
                    [-1.0, -1.0],
                    [2.0, 2.0],
                ),
                ParamDescriptor::point2d(
                    "top_left",
                    "Top Left",
                    "Normalized position of the top-left quadrilateral corner",
                    [0.0, 1.0],
                    [-1.0, -1.0],
                    [2.0, 2.0],
                ),
                ParamDescriptor::point2d(
                    "top_right",
                    "Top Right",
                    "Normalized position of the top-right quadrilateral corner",
                    [1.0, 1.0],
                    [-1.0, -1.0],
                    [2.0, 2.0],
                ),
                ParamDescriptor::boolean(
                    "invert",
                    "Rectify (Unwarp)",
                    "Unwarp the region inside the four source corners back to full frame",
                    false,
                ),
                ParamDescriptor::double(
                    "edge_softness",
                    "Edge Softness",
                    "Normalized smooth feather width along the quadrilateral border",
                    0.0,
                    0.0,
                    0.05,
                ),
            ],
        }
    }

    fn overlay_spec(&self, _params: &ParamSet) -> Option<OverlaySpec> {
        let col = [0.15, 0.90, 1.0, 1.0];
        Some(
            OverlaySpec::polygon(
                vec![
                    OverlayHandle::new("bottom_left", "Bottom Left")
                        .with_color(col)
                        .with_shape(HandleShape::Square),
                    OverlayHandle::new("bottom_right", "Bottom Right")
                        .with_color(col)
                        .with_shape(HandleShape::Square),
                    OverlayHandle::new("top_right", "Top Right")
                        .with_color(col)
                        .with_shape(HandleShape::Square),
                    OverlayHandle::new("top_left", "Top Left")
                        .with_color(col)
                        .with_shape(HandleShape::Square),
                ],
                col,
            )
            .with_group_move("Move Quad"),
        )
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        Self::corners_are_identity(params).then_some(IdentityClip::Source)
    }

    fn render(
        &self,
        inputs: &RenderInputs<'_>,
        output: &mut LinearFrame,
        params: &ParamSet,
        ctx: &RenderContext<'_>,
        _pool: &mut BufferPool,
    ) -> CoreResult<()> {
        let Some(src) = inputs.source else {
            return Err(CoreError::MissingInputClip("Source"));
        };
        let width = src.width();
        let height = src.height();
        output.resize_clear(width, height)?;
        if Self::corners_are_identity(params) {
            return output.copy_from(src);
        }

        let bl = params.get_point2d("bottom_left", [0.0, 0.0], [-1.0, -1.0], [2.0, 2.0]);
        let br = params.get_point2d("bottom_right", [1.0, 0.0], [-1.0, -1.0], [2.0, 2.0]);
        let tl = params.get_point2d("top_left", [0.0, 1.0], [-1.0, -1.0], [2.0, 2.0]);
        let tr = params.get_point2d("top_right", [1.0, 1.0], [-1.0, -1.0], [2.0, 2.0]);
        let invert = params.get_bool("invert", false);
        let soft = params.get_double("edge_softness", 0.0, 0.0, 0.05) as f32;

        let Some(forward) = Homography::unit_square_to_quad(bl, br, tr, tl) else {
            return Ok(());
        };
        let Some(sample_map) = (if invert {
            Some(forward)
        } else {
            forward.inverse()
        }) else {
            return Ok(());
        };

        let inv_w = safe_div_f32(1.0, width as f32, 1.0);
        let inv_h = safe_div_f32(1.0, height as f32, 1.0);

        render_rows_parallel(output, ctx.abort, |y, out_row| {
            let v = (y as f32 + 0.5) * inv_h;
            for (x, o) in out_row.iter_mut().enumerate() {
                let u = (x as f32 + 0.5) * inv_w;
                let Some((su, sv)) = sample_map.map_point(u, v) else {
                    *o = Rgba32F::TRANSPARENT;
                    continue;
                };
                if !(0.0..=1.0).contains(&su) || !(0.0..=1.0).contains(&sv) {
                    *o = Rgba32F::TRANSPARENT;
                    continue;
                }
                let mut px = src.sample_bilinear(su, sv, true);
                if soft > 1e-6 {
                    let edge_d = su.min(1.0 - su).min(sv).min(1.0 - sv);
                    if edge_d < soft {
                        let t = safe_clamp_f32(edge_d / soft, 0.0, 1.0);
                        let mask = t * t * (3.0 - 2.0 * t);
                        px.a *= mask;
                        if px.a <= 1e-6 {
                            px = Rgba32F::TRANSPARENT;
                        }
                    }
                }
                *o = px;
            }
        })
    }
}

/// OpenFX identifier for the TrackerMan Mesh Warp deformable surface plugin.
pub const MESH_WARP_ID: &str = "br.com.bulldog.complements.tracker_man.mesh_warp";

const MESH_INTERP_MODES: [&str; 2] = ["Smooth Curved (Biquadratic)", "Bilinear Grid"];
const MESH_EDGE_MODES: [&str; 2] = ["Transparent", "Clamp Edge"];

const MESH_POINT_SPECS: [(&str, &str, [f64; 2]); 9] = [
    ("p00", "Bottom Left", [0.0, 0.0]),
    ("p10", "Bottom Center", [0.5, 0.0]),
    ("p20", "Bottom Right", [1.0, 0.0]),
    ("p01", "Middle Left", [0.0, 0.5]),
    ("p11", "Center", [0.5, 0.5]),
    ("p21", "Middle Right", [1.0, 0.5]),
    ("p02", "Top Left", [0.0, 1.0]),
    ("p12", "Top Center", [0.5, 1.0]),
    ("p22", "Top Right", [1.0, 1.0]),
];

#[derive(Clone, Copy)]
struct MeshGrid3x3 {
    pts: [[f32; 2]; 9],
    bilinear: bool,
}

impl MeshGrid3x3 {
    #[inline]
    fn pt(&self, ix: usize, iy: usize) -> [f32; 2] {
        self.pts.get(iy * 3 + ix).copied().unwrap_or([0.5, 0.5])
    }

    /// Evaluates surface position `(x, y)` and analytical 2x2 Jacobian `(dx/ds, dx/dt, dy/ds, dy/dt)`.
    #[inline]
    fn eval_with_jacobian(&self, s: f32, t: f32) -> ([f32; 2], [f32; 4]) {
        if self.bilinear {
            let (ix, ls) = if s < 0.5 {
                (0usize, s * 2.0)
            } else {
                (1usize, (s - 0.5) * 2.0)
            };
            let (iy, lt) = if t < 0.5 {
                (0usize, t * 2.0)
            } else {
                (1usize, (t - 0.5) * 2.0)
            };
            let p00 = self.pt(ix, iy);
            let p10 = self.pt(ix + 1, iy);
            let p01 = self.pt(ix, iy + 1);
            let p11 = self.pt(ix + 1, iy + 1);

            let oms = 1.0 - ls;
            let omt = 1.0 - lt;
            let x = p00[0] * oms * omt + p10[0] * ls * omt + p01[0] * oms * lt + p11[0] * ls * lt;
            let y = p00[1] * oms * omt + p10[1] * ls * omt + p01[1] * oms * lt + p11[1] * ls * lt;

            let dx_ds = 2.0 * ((p10[0] - p00[0]) * omt + (p11[0] - p01[0]) * lt);
            let dx_dt = 2.0 * ((p01[0] - p00[0]) * oms + (p11[0] - p10[0]) * ls);
            let dy_ds = 2.0 * ((p10[1] - p00[1]) * omt + (p11[1] - p01[1]) * lt);
            let dy_dt = 2.0 * ((p01[1] - p00[1]) * oms + (p11[1] - p10[1]) * ls);
            ([x, y], [dx_ds, dx_dt, dy_ds, dy_dt])
        } else {
            // Exact quadratic Lagrange basis interpolating nodes {0.0, 0.5, 1.0}.
            let bx = [
                (1.0 - s) * (1.0 - 2.0 * s),
                4.0 * s * (1.0 - s),
                s * (2.0 * s - 1.0),
            ];
            let by = [
                (1.0 - t) * (1.0 - 2.0 * t),
                4.0 * t * (1.0 - t),
                t * (2.0 * t - 1.0),
            ];
            let dbx = [4.0 * s - 3.0, 4.0 - 8.0 * s, 4.0 * s - 1.0];
            let dby = [4.0 * t - 3.0, 4.0 - 8.0 * t, 4.0 * t - 1.0];

            let (mut x, mut y) = (0.0_f32, 0.0_f32);
            let (mut dx_ds, mut dx_dt, mut dy_ds, mut dy_dt) = (0.0_f32, 0.0_f32, 0.0_f32, 0.0_f32);
            for (iy, (&wy, &dwy)) in by.iter().zip(dby.iter()).enumerate() {
                for (ix, (&wx, &dwx)) in bx.iter().zip(dbx.iter()).enumerate() {
                    let p = self.pt(ix, iy);
                    let w = wx * wy;
                    let dws = dwx * wy;
                    let dwt = wx * dwy;
                    x += p[0] * w;
                    y += p[1] * w;
                    dx_ds += p[0] * dws;
                    dx_dt += p[0] * dwt;
                    dy_ds += p[1] * dws;
                    dy_dt += p[1] * dwt;
                }
            }
            ([x, y], [dx_ds, dx_dt, dy_ds, dy_dt])
        }
    }

    /// Solves `F(s, t) = (u, v)` via bounded damped Newton-Raphson with analytical Jacobian.
    #[inline]
    fn invert_point(&self, target_u: f32, target_v: f32) -> Option<(f32, f32)> {
        let mut s = target_u;
        let mut t = target_v;
        for _ in 0..10 {
            let ([fx, fy], [j00, j01, j10, j11]) = self.eval_with_jacobian(s, t);
            let rx = fx - target_u;
            let ry = fy - target_v;
            let err2 = rx * rx + ry * ry;
            if err2 <= 1e-10 {
                return Some((s, t));
            }
            let det = j00 * j11 - j01 * j10;
            if !det.is_finite() || det.abs() <= 1e-7 {
                return None;
            }
            let inv_det = 1.0 / det;
            let ds = safe_clamp_f32((j11 * rx - j01 * ry) * inv_det, -0.35, 0.35);
            let dt = safe_clamp_f32((-j10 * rx + j00 * ry) * inv_det, -0.35, 0.35);
            s -= ds;
            t -= dt;
            if !s.is_finite() || !t.is_finite() || s.abs() > 4.0 || t.abs() > 4.0 {
                return None;
            }
        }
        let ([fx, fy], _) = self.eval_with_jacobian(s, t);
        let err2 = (fx - target_u).powi(2) + (fy - target_v).powi(2);
        if err2 <= 1e-4 { Some((s, t)) } else { None }
    }
}

/// Deformable 3x3 control-point surface warp supporting smooth curved biquadratic
/// interpolation and piecewise bilinear grid warping with optional unwarp mode.
#[derive(Debug, Default)]
pub struct MeshWarpEffect;

impl MeshWarpEffect {
    fn grid_is_identity(params: &ParamSet) -> bool {
        for &(name, _, def) in &MESH_POINT_SPECS {
            let p = params.get_point2d(name, def, [-1.0, -1.0], [2.0, 2.0]);
            if (p[0] - def[0] as f32).abs() > 1e-5 || (p[1] - def[1] as f32).abs() > 1e-5 {
                return false;
            }
        }
        true
    }
}

impl EffectPlugin for MeshWarpEffect {
    fn descriptor(&self) -> EffectDescriptor {
        let mut params: Vec<ParamDescriptor> = MESH_POINT_SPECS
            .iter()
            .map(|&(name, label, def)| {
                ParamDescriptor::point2d(
                    name,
                    label,
                    format!("Normalized 3x3 mesh control point ({label})"),
                    def,
                    [-1.0, -1.0],
                    [2.0, 2.0],
                )
            })
            .collect();
        params.push(ParamDescriptor::choice(
            "interpolation",
            "Surface Mode",
            "Smooth curved biquadratic surface or piecewise bilinear grid",
            0,
            &MESH_INTERP_MODES,
        ));
        params.push(ParamDescriptor::boolean(
            "invert",
            "Rectify (Unwarp)",
            "Unwarps a curved surface defined by the 3x3 mesh back to flat frame",
            false,
        ));
        params.push(ParamDescriptor::choice(
            "edge_mode",
            "Edge Mode",
            "Sampling behavior outside the warped mesh boundary",
            0,
            &MESH_EDGE_MODES,
        ));

        EffectDescriptor {
            identifier: MESH_WARP_ID.to_owned(),
            label: "Bulldog Mesh Warp".to_owned(),
            grouping: "Bulldog TrackerMan".to_owned(),
            description: "Deformable 3x3 control-point mesh warp for curved surface insertion and smooth grid rectification.".to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params,
        }
    }

    fn overlay_spec(&self, _params: &ParamSet) -> Option<OverlaySpec> {
        let col = [0.35, 0.85, 1.0, 1.0];
        let handles = MESH_POINT_SPECS
            .iter()
            .map(|&(name, label, _)| {
                OverlayHandle::new(name, label)
                    .with_color(col)
                    .with_shape(HandleShape::Circle)
            })
            .collect();
        let grid_edges: [(usize, usize); 12] = [
            (0, 1),
            (1, 2),
            (3, 4),
            (4, 5),
            (6, 7),
            (7, 8),
            (0, 3),
            (3, 6),
            (1, 4),
            (4, 7),
            (2, 5),
            (5, 8),
        ];
        let segments = grid_edges
            .iter()
            .map(|&(a, b)| OverlaySegment {
                from_handle: a,
                to_handle: b,
                color: [0.35, 0.85, 1.0, 0.8],
                dashed: false,
            })
            .collect();
        Some(OverlaySpec::new(handles, segments, Vec::new()).with_group_move("Move Mesh"))
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        Self::grid_is_identity(params).then_some(IdentityClip::Source)
    }

    fn render(
        &self,
        inputs: &RenderInputs<'_>,
        output: &mut LinearFrame,
        params: &ParamSet,
        ctx: &RenderContext<'_>,
        _pool: &mut BufferPool,
    ) -> CoreResult<()> {
        let Some(src) = inputs.source else {
            return Err(CoreError::MissingInputClip("Source"));
        };
        let width = src.width();
        let height = src.height();
        output.resize_clear(width, height)?;
        if Self::grid_is_identity(params) {
            return output.copy_from(src);
        }

        let mut pts = [[0.0_f32; 2]; 9];
        for (slot, &(name, _, def)) in pts.iter_mut().zip(MESH_POINT_SPECS.iter()) {
            *slot = params.get_point2d(name, def, [-1.0, -1.0], [2.0, 2.0]);
        }
        let bilinear = params.get_choice("interpolation", 0, MESH_INTERP_MODES.len()) == 1;
        let invert = params.get_bool("invert", false);
        let clamp_edge = params.get_choice("edge_mode", 0, MESH_EDGE_MODES.len()) == 1;

        let grid = MeshGrid3x3 { pts, bilinear };
        let inv_w = safe_div_f32(1.0, width as f32, 1.0);
        let inv_h = safe_div_f32(1.0, height as f32, 1.0);

        render_rows_parallel(output, ctx.abort, |y, out_row| {
            let v = (y as f32 + 0.5) * inv_h;
            for (x, o) in out_row.iter_mut().enumerate() {
                let u = (x as f32 + 0.5) * inv_w;
                let sample_uv = if invert {
                    let ([su, sv], _) = grid.eval_with_jacobian(u, v);
                    Some((su, sv))
                } else {
                    grid.invert_point(u, v)
                };

                let Some((su, sv)) = sample_uv else {
                    *o = Rgba32F::TRANSPARENT;
                    continue;
                };
                if !clamp_edge && (!(0.0..=1.0).contains(&su) || !(0.0..=1.0).contains(&sv)) {
                    *o = Rgba32F::TRANSPARENT;
                    continue;
                }
                *o = src.sample_bilinear(su, sv, clamp_edge);
            }
        })
    }
}

/// Returns static descriptors for every plugin in the TrackerMan suite.
#[must_use]
pub fn suite_descriptors() -> Vec<EffectDescriptor> {
    suite_plugins()
        .into_iter()
        .map(|p| p.descriptor())
        .collect()
}

/// Instantiates every plugin in the TrackerMan suite.
#[must_use]
pub fn suite_plugins() -> Vec<Box<dyn EffectPlugin>> {
    vec![
        Box::new(PlanarTransformEffect),
        Box::new(LensUndistortEffect),
        Box::new(CornerInsertEffect),
        Box::new(MeshWarpEffect),
        Box::new(CleanPlateFillEffect),
        Box::new(PlanarTrackerEffect::default()),
        Box::new(SurfaceStabilizeEffect),
        Box::new(WireEraseEffect),
        Box::new(ClonePatchEffect),
        Box::new(PolyMatteEffect),
        Box::new(RollingShutterEffect),
    ]
}

bulldog_ofx::register_ofx_suite!(
    (
        TRACKER_MAN_PLANAR_TRANSFORM,
        c"br.com.bulldog.complements.tracker_man.planar_transform",
        1,
        0,
        || Box::new(PlanarTransformEffect)
    ),
    (
        TRACKER_MAN_LENS_UNDISTORT,
        c"br.com.bulldog.complements.tracker_man.lens_undistort",
        1,
        0,
        || Box::new(LensUndistortEffect)
    ),
    (
        TRACKER_MAN_CORNER_INSERT,
        c"br.com.bulldog.complements.tracker_man.corner_insert",
        1,
        0,
        || Box::new(CornerInsertEffect)
    ),
    (
        TRACKER_MAN_MESH_WARP,
        c"br.com.bulldog.complements.tracker_man.mesh_warp",
        1,
        0,
        || Box::new(MeshWarpEffect)
    ),
    (
        TRACKER_MAN_CLEAN_PLATE_FILL,
        c"br.com.bulldog.complements.tracker_man.clean_plate_fill",
        1,
        0,
        || Box::new(CleanPlateFillEffect)
    ),
    (
        TRACKER_MAN_PLANAR_TRACKER,
        c"br.com.bulldog.complements.tracker_man.planar_tracker",
        1,
        0,
        || Box::new(PlanarTrackerEffect::default())
    ),
    (
        TRACKER_MAN_SURFACE_STABILIZE,
        c"br.com.bulldog.complements.tracker_man.surface_stabilize",
        1,
        0,
        || Box::new(SurfaceStabilizeEffect)
    ),
    (
        TRACKER_MAN_WIRE_ERASE,
        c"br.com.bulldog.complements.tracker_man.wire_erase",
        1,
        0,
        || Box::new(WireEraseEffect)
    ),
    (
        TRACKER_MAN_CLONE_PATCH,
        c"br.com.bulldog.complements.tracker_man.clone_patch",
        1,
        0,
        || Box::new(ClonePatchEffect)
    ),
    (
        TRACKER_MAN_POLY_MATTE,
        c"br.com.bulldog.complements.tracker_man.poly_matte",
        1,
        0,
        || Box::new(PolyMatteEffect)
    ),
    (
        TRACKER_MAN_ROLLING_SHUTTER,
        c"br.com.bulldog.complements.tracker_man.rolling_shutter",
        1,
        0,
        || Box::new(RollingShutterEffect)
    ),
);

#[cfg(test)]
mod tests {
    use bulldog_core::{BackendKind, NeverAbort, ParamValue, RectD, RectI};
    use bulldog_ofx::validate_suite;

    use super::*;

    #[test]
    fn planar_transform_identity_and_translation() {
        assert!(validate_suite(&suite_descriptors()).is_ok());

        let effect = PlanarTransformEffect;
        let defaults = ParamSet::defaults_from(&effect.descriptor().params);
        assert_eq!(
            effect.is_identity(&defaults, 0.0),
            Some(IdentityClip::Source)
        );

        let mut pool = BufferPool::new();
        let mut src = pool.acquire(16, 16).unwrap();
        for px in src.pixels_mut() {
            *px = Rgba32F::WHITE;
        }
        let mut out = pool.acquire(16, 16).unwrap();
        let mut shifted = defaults;
        shifted.insert("translate", ParamValue::Point2D([0.5, 0.0]));
        assert!(effect.is_identity(&shifted, 0.0).is_none());

        let ctx = RenderContext {
            frame_time: 0.0,
            render_scale: [1.0, 1.0],
            bounds: RectI::new(0, 0, 16, 16),
            rod: RectD::new(0.0, 0.0, 16.0, 16.0),
            color_space: bulldog_core::ColorSpace::Linear,
            premult: bulldog_core::PreMultiplication::UnPreMultiplied,
            backend: BackendKind::Cpu,
            abort: &NeverAbort,
        };
        let inputs = RenderInputs {
            source: Some(&src),
            source_from: None,
            source_to: None,
            ..Default::default()
        };
        effect
            .render(&inputs, &mut out, &shifted, &ctx, &mut pool)
            .unwrap();

        // Left half shifted right -> transparent border on x = 0, white on x = 12
        assert_eq!(out.get_pixel(0, 8).unwrap().a, 0.0);
        assert!(out.get_pixel(12, 8).unwrap().r > 0.95);
    }

    #[test]
    fn lens_undistort_identity_radial_warp_and_edge_modes() {
        assert!(validate_suite(&suite_descriptors()).is_ok());

        let defaults = ParamSet::defaults_from(&LensUndistortEffect.descriptor().params);
        assert_eq!(
            LensUndistortEffect.is_identity(&defaults, 0.0),
            Some(IdentityClip::Source)
        );

        let mut undistort = defaults.clone();
        undistort.insert("k1", ParamValue::Double(0.4));
        assert_eq!(LensUndistortEffect.is_identity(&undistort, 0.0), None);

        let model = RadialLensModel::from_params(&undistort);
        // Center stays fixed; corners map outside [0, 1] under positive k1.
        let (cu, cv) = model.map_uv(0.5, 0.5, 1.0);
        assert!((cu - 0.5).abs() < 1e-6 && (cv - 0.5).abs() < 1e-6);
        let (eu, ev) = model.map_uv(1.0, 1.0, 1.0);
        assert!(eu > 1.05 && ev > 1.05);

        let mut pool = BufferPool::new();
        let mut src = pool.acquire(17, 17).unwrap();
        src.pixels_mut().fill(Rgba32F::WHITE);
        let ctx = RenderContext {
            frame_time: 0.0,
            render_scale: [1.0, 1.0],
            bounds: RectI::new(0, 0, 17, 17),
            rod: RectD::new(0.0, 0.0, 17.0, 17.0),
            color_space: bulldog_core::ColorSpace::Linear,
            premult: bulldog_core::PreMultiplication::UnPreMultiplied,
            backend: BackendKind::Cpu,
            abort: &NeverAbort,
        };
        let inputs = RenderInputs {
            source: Some(&src),
            source_from: None,
            source_to: None,
            ..Default::default()
        };
        let mut out_trans = pool.acquire(1, 1).unwrap();
        LensUndistortEffect
            .render(&inputs, &mut out_trans, &undistort, &ctx, &mut pool)
            .unwrap();
        // Transparent mode exposes alpha=0 at corners while center stays opaque.
        assert_eq!(out_trans.get_pixel(0, 0).unwrap().a, 0.0);
        assert!((out_trans.get_pixel(8, 8).unwrap().a - 1.0).abs() < 1e-6);

        // Mirror mode keeps corners opaque.
        undistort.insert("edge_mode", ParamValue::Choice(2));
        let mut out_mirror = pool.acquire(1, 1).unwrap();
        LensUndistortEffect
            .render(&inputs, &mut out_mirror, &undistort, &ctx, &mut pool)
            .unwrap();
        assert!((out_mirror.get_pixel(0, 0).unwrap().a - 1.0).abs() < 1e-6);
    }

    #[test]
    fn corner_insert_maps_trapezoid_rectifies_back_and_survives_degenerate_quads() {
        assert!(validate_suite(&suite_descriptors()).is_ok());

        let effect = CornerInsertEffect;
        let defaults = ParamSet::defaults_from(&effect.descriptor().params);
        assert_eq!(
            effect.is_identity(&defaults, 0.0),
            Some(IdentityClip::Source)
        );

        let (w, h) = (32u32, 32u32);
        let mut pool = BufferPool::new();
        let mut src = pool.acquire(w, h).unwrap();
        for y in 0..h {
            for x in 0..w {
                src.set_pixel(
                    x,
                    y,
                    Rgba32F::new(
                        (x as f32 + 0.5) / w as f32,
                        (y as f32 + 0.5) / h as f32,
                        0.75,
                        1.0,
                    ),
                );
            }
        }

        let mut warp = defaults.clone();
        warp.insert("bottom_left", ParamValue::Point2D([0.15, 0.1]));
        warp.insert("bottom_right", ParamValue::Point2D([0.85, 0.15]));
        warp.insert("top_left", ParamValue::Point2D([0.25, 0.85]));
        warp.insert("top_right", ParamValue::Point2D([0.75, 0.9]));
        assert_eq!(effect.is_identity(&warp, 0.0), None);

        let ctx = RenderContext {
            frame_time: 0.0,
            render_scale: [1.0, 1.0],
            bounds: RectI::new(0, 0, w as i32, h as i32),
            rod: RectD::new(0.0, 0.0, f64::from(w), f64::from(h)),
            color_space: bulldog_core::ColorSpace::Linear,
            premult: bulldog_core::PreMultiplication::UnPreMultiplied,
            backend: BackendKind::Cpu,
            abort: &NeverAbort,
        };
        let mut inserted = pool.acquire(1, 1).unwrap();
        effect
            .render(
                &RenderInputs {
                    source: Some(&src),
                    source_from: None,
                    source_to: None,
                    ..Default::default()
                },
                &mut inserted,
                &warp,
                &ctx,
                &mut pool,
            )
            .unwrap();

        // Corners outside trapezoid are transparent; center is opaque with intact gradient.
        assert_eq!(inserted.get_pixel(0, 0).unwrap(), Rgba32F::TRANSPARENT);
        assert_eq!(
            inserted.get_pixel(w - 1, h - 1).unwrap(),
            Rgba32F::TRANSPARENT
        );
        assert!((inserted.get_pixel(w / 2, h / 2).unwrap().a - 1.0).abs() < 1e-5);
        assert!(inserted.get_pixel(22, 16).unwrap().r > inserted.get_pixel(10, 16).unwrap().r);
        assert!(inserted.get_pixel(16, 22).unwrap().g > inserted.get_pixel(16, 10).unwrap().g);

        // Rectify (invert = true) recovers the original unwarped frame from the trapezoid.
        let mut rectify = warp;
        rectify.insert("invert", ParamValue::Bool(true));
        let mut recovered = pool.acquire(1, 1).unwrap();
        effect
            .render(
                &RenderInputs {
                    source: Some(&inserted),
                    source_from: None,
                    source_to: None,
                    ..Default::default()
                },
                &mut recovered,
                &rectify,
                &ctx,
                &mut pool,
            )
            .unwrap();
        let orig_mid = src.get_pixel(16, 16).unwrap();
        let rec_mid = recovered.get_pixel(16, 16).unwrap();
        assert!((rec_mid.r - orig_mid.r).abs() < 0.08 && (rec_mid.g - orig_mid.g).abs() < 0.08);

        // Degenerate collapsed quad renders cleanly as transparent without panic or NaN.
        let mut collapsed = defaults;
        for name in ["bottom_left", "bottom_right", "top_left", "top_right"] {
            collapsed.insert(name, ParamValue::Point2D([0.5, 0.5]));
        }
        let mut deg = pool.acquire(1, 1).unwrap();
        effect
            .render(
                &RenderInputs {
                    source: Some(&src),
                    source_from: None,
                    source_to: None,
                    ..Default::default()
                },
                &mut deg,
                &collapsed,
                &ctx,
                &mut pool,
            )
            .unwrap();
        assert!(deg.pixels().iter().all(|p| *p == Rgba32F::TRANSPARENT));
    }

    #[test]
    fn mesh_warp_bends_smoothly_roundtrips_with_invert_and_respects_identity() {
        assert!(validate_suite(&suite_descriptors()).is_ok());

        let effect = MeshWarpEffect;
        let defaults = ParamSet::defaults_from(&effect.descriptor().params);
        assert_eq!(
            effect.is_identity(&defaults, 0.0),
            Some(IdentityClip::Source)
        );

        let (w, h) = (32u32, 32u32);
        let mut pool = BufferPool::new();
        let mut src = pool.acquire(w, h).unwrap();
        for y in 0..h {
            for x in 0..w {
                src.set_pixel(
                    x,
                    y,
                    Rgba32F::new(
                        (x as f32 + 0.5) / w as f32,
                        (y as f32 + 0.5) / h as f32,
                        0.5,
                        1.0,
                    ),
                );
            }
        }

        let ctx = RenderContext {
            frame_time: 0.0,
            render_scale: [1.0, 1.0],
            bounds: RectI::new(0, 0, w as i32, h as i32),
            rod: RectD::new(0.0, 0.0, f64::from(w), f64::from(h)),
            color_space: bulldog_core::ColorSpace::Linear,
            premult: bulldog_core::PreMultiplication::UnPreMultiplied,
            backend: BackendKind::Cpu,
            abort: &NeverAbort,
        };

        // Pull center control point upward by +0.18 in smooth curved mode.
        let mut warp = defaults.clone();
        warp.insert("p11", ParamValue::Point2D([0.5, 0.68]));
        assert_eq!(effect.is_identity(&warp, 0.0), None);

        let mut warped = pool.acquire(1, 1).unwrap();
        effect
            .render(
                &RenderInputs {
                    source: Some(&src),
                    source_from: None,
                    source_to: None,
                    ..Default::default()
                },
                &mut warped,
                &warp,
                &ctx,
                &mut pool,
            )
            .unwrap();

        // Source center (green = 0.5) moved upward to y ~ 0.68 (row 21), so row 16 samples lower green.
        let mid_before = src.get_pixel(16, 16).unwrap().g;
        let mid_after = warped.get_pixel(16, 16).unwrap().g;
        assert!(
            mid_after < mid_before - 0.1,
            "upward center pull should shift lower green into center: before={mid_before} after={mid_after}"
        );

        // Rectify (invert = true) recovers the original center pixel from the warped image.
        let mut rectify = warp;
        rectify.insert("invert", ParamValue::Bool(true));
        let mut recovered = pool.acquire(1, 1).unwrap();
        effect
            .render(
                &RenderInputs {
                    source: Some(&warped),
                    source_from: None,
                    source_to: None,
                    ..Default::default()
                },
                &mut recovered,
                &rectify,
                &ctx,
                &mut pool,
            )
            .unwrap();
        let rec_mid = recovered.get_pixel(16, 16).unwrap().g;
        assert!(
            (rec_mid - mid_before).abs() < 0.05,
            "unwarp should recover original center green: orig={mid_before} rec={rec_mid}"
        );
    }
}
