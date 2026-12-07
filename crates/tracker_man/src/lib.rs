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

use bulldog_core::{
    BufferPool, CoreError, CoreResult, EffectContext, EffectDescriptor, EffectPlugin, IdentityClip,
    LinearFrame, ParamDescriptor, ParamSet, RenderContext, RenderInputs, Rgba32F,
    render_rows_parallel, safe_clamp_f32, safe_div_f32, sanitize_f32,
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
}
