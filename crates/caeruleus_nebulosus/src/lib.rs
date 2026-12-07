//! **Bulldog Caeruleus Nebulosus** — Production utilities, framing mattes, and essential video tools.

#![deny(
    unsafe_code,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::unimplemented,
    clippy::todo,
    clippy::unreachable
)]

use core::f32::consts::{PI, TAU};

use bulldog_core::{
    BufferPool, CoreError, CoreResult, EffectContext, EffectDescriptor, EffectPlugin, IdentityClip,
    LinearFrame, ParamDescriptor, ParamSet, RenderContext, RenderInputs, Rgba32F,
    render_rows_parallel, safe_clamp_f32, safe_div_f32, sanitize_f32,
};

/// OpenFX identifier for the Caeruleus Nebulosus Letterbox Matte utility.
pub const LETTERBOX_MATTE_ID: &str =
    "br.com.bulldog.complements.caeruleus_nebulosus.letterbox_matte";

/// Resolution-independent anti-aliased letterbox / aspect-ratio framing matte.
#[derive(Debug, Default)]
pub struct LetterboxMatteEffect;

impl EffectPlugin for LetterboxMatteEffect {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: LETTERBOX_MATTE_ID.to_owned(),
            label: "Bulldog Letterbox Matte".to_owned(),
            grouping: "Bulldog Caeruleus Nebulosus".to_owned(),
            description: "Resolution-independent top and bottom framing matte with feathered edge."
                .to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params: vec![
                ParamDescriptor::double(
                    "bar_height",
                    "Bar Height",
                    "Normalized height of each matte bar (0.0 to 0.45 of frame height)",
                    0.12,
                    0.0,
                    0.45,
                ),
                ParamDescriptor::double(
                    "feather",
                    "Feather",
                    "Normalized edge feathering width",
                    0.002,
                    0.0,
                    0.1,
                ),
                ParamDescriptor::double("opacity", "Opacity", "Matte opacity", 1.0, 0.0, 1.0),
                ParamDescriptor::rgba(
                    "color",
                    "Matte Color",
                    "Linear color of the letterbox bars",
                    [0.0, 0.0, 0.0, 1.0],
                ),
            ],
        }
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        let bar = params.get_double("bar_height", 0.12, 0.0, 0.45);
        let opacity = params.get_double("opacity", 1.0, 0.0, 1.0);
        if bar <= 1e-6 || opacity <= 1e-6 {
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
        let bar = params.get_double("bar_height", 0.12, 0.0, 0.45) as f32;
        let feather = params.get_double("feather", 0.002, 0.0, 0.1) as f32;
        let opacity = params.get_double("opacity", 1.0, 0.0, 1.0) as f32;
        let [cr, cg, cb, ca] = params.get_rgba("color", [0.0, 0.0, 0.0, 1.0]);
        let matte_color = Rgba32F::new(cr, cg, cb, ca);

        let width = src.width();
        let height = src.height();
        output.resize_clear(width, height)?;

        let inv_h = safe_div_f32(1.0, height as f32, 1.0);
        let src_pixels = src.pixels();
        let w_usize = width as usize;

        render_rows_parallel(output, ctx.abort, |y, out_row| {
            let v = (y as f32 + 0.5) * inv_h;
            let dist_from_edge = v.min(1.0 - v);
            let mask = if feather <= 1e-6 {
                if dist_from_edge < bar { 1.0 } else { 0.0 }
            } else {
                let t = safe_clamp_f32((bar - dist_from_edge) / feather + 0.5, 0.0, 1.0);
                t * t * (3.0 - 2.0 * t)
            };
            let blend = safe_clamp_f32(mask * opacity * matte_color.a, 0.0, 1.0);

            let start = (y as usize).saturating_mul(w_usize);
            if let Some(s_row) = src_pixels.get(start..start + w_usize) {
                for (s, o) in s_row.iter().zip(out_row.iter_mut()) {
                    if blend <= 1e-6 {
                        *o = *s;
                    } else {
                        let fg = Rgba32F::new(matte_color.r, matte_color.g, matte_color.b, blend);
                        *o = fg.over(*s);
                    }
                }
            }
        })
    }
}

/// OpenFX identifier for the Caeruleus Nebulosus Shape Matte utility.
pub const SHAPE_MATTE_ID: &str = "br.com.bulldog.complements.caeruleus_nebulosus.shape_matte";

const SHAPE_KINDS: [&str; 3] = ["Ellipse", "Rounded Rect", "Polygon"];

/// Geometric 2D signed-distance mask supporting ellipse, rounded rectangle, and regular N-gon.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ShapeMask {
    shape: usize,
    center: [f32; 2],
    rx: f32,
    ry: f32,
    corner_radius: f32,
    sides: f32,
    cos_r: f32,
    sin_r: f32,
    feather: f32,
    invert: bool,
    opacity: f32,
}

impl ShapeMask {
    /// Builds the mask geometry from effect parameters.
    #[must_use]
    pub fn from_params(params: &ParamSet) -> Self {
        let shape = params.get_choice("shape", 0, SHAPE_KINDS.len());
        let center = params.get_point2d("center", [0.5, 0.5], [0.0, 0.0], [1.0, 1.0]);
        let rx = (params.get_double("width", 0.6, 0.0, 2.0) as f32) * 0.5;
        let ry = (params.get_double("height", 0.6, 0.0, 2.0) as f32) * 0.5;
        let corner_radius = params.get_double("corner_radius", 0.15, 0.0, 1.0) as f32;
        let sides = params.get_int("sides", 6, 3, 12) as f32;
        let rot = (params.get_double("rotation", 0.0, -180.0, 180.0) as f32).to_radians();
        let (sin_r, cos_r) = (-rot).sin_cos();
        let feather = params.get_double("feather", 0.02, 0.0, 0.5) as f32;
        let invert = params.get_bool("invert", false);
        let opacity = params.get_double("opacity", 1.0, 0.0, 1.0) as f32;

        Self {
            shape,
            center,
            rx,
            ry,
            corner_radius,
            sides,
            cos_r,
            sin_r,
            feather,
            invert,
            opacity,
        }
    }

    /// Signed distance to the shape boundary in isotropic height units (`< 0` inside, `> 0` outside).
    #[inline]
    #[must_use]
    pub fn signed_distance(&self, u: f32, v: f32, aspect: f32) -> f32 {
        let aspect = if aspect.is_finite() && aspect > 1e-4 {
            aspect
        } else {
            1.0
        };
        let dx = (sanitize_f32(u, self.center[0]) - self.center[0]) * aspect;
        let dy = sanitize_f32(v, self.center[1]) - self.center[1];
        let px = dx * self.cos_r - dy * self.sin_r;
        let py = dx * self.sin_r + dy * self.cos_r;

        if self.rx <= 1e-5 || self.ry <= 1e-5 {
            return (px * px + py * py).sqrt();
        }

        match self.shape {
            1 => {
                // Exact Euclidean SDF for a rounded rectangle.
                let r =
                    (self.corner_radius * self.rx.min(self.ry)).clamp(0.0, self.rx.min(self.ry));
                let qx = px.abs() - (self.rx - r);
                let qy = py.abs() - (self.ry - r);
                let ox = qx.max(0.0);
                let oy = qy.max(0.0);
                (ox * ox + oy * oy).sqrt() + qx.max(qy).min(0.0) - r
            }
            2 => {
                // Exact regular N-gon SDF in normalized unit circle, scaled back by min half-extent.
                let nx = px / self.rx;
                let ny = py / self.ry;
                let sector = TAU / self.sides;
                let half = PI / self.sides;
                let theta = ny.atan2(nx);
                let local = (theta + half).rem_euclid(sector) - half;
                let r_len = (nx * nx + ny * ny).sqrt();
                let edge_d = r_len * local.cos() - half.cos();
                let edge_t = (r_len * local.sin().abs() - half.sin()).max(0.0);
                let unit_sdf = if edge_d > 0.0 {
                    (edge_d * edge_d + edge_t * edge_t).sqrt()
                } else {
                    edge_d
                };
                unit_sdf * self.rx.min(self.ry)
            }
            _ => {
                // Gradient-normalized ellipse SDF (exact for circles, uniform feather on ellipses).
                let nx = px / self.rx;
                let ny = py / self.ry;
                let k0 = (nx * nx + ny * ny).sqrt();
                let gx = nx / self.rx;
                let gy = ny / self.ry;
                let k1 = (gx * gx + gy * gy).sqrt();
                if k1 > 1e-6 {
                    k0 * (k0 - 1.0) / k1
                } else {
                    -self.rx.min(self.ry)
                }
            }
        }
    }

    /// Evaluates the alpha multiplier in `[0.0, 1.0]` at normalized coordinates `(u, v)`.
    #[inline]
    #[must_use]
    pub fn coverage(&self, u: f32, v: f32, aspect: f32) -> f32 {
        let d = self.signed_distance(u, v, aspect);
        let inside = if self.feather <= 1e-6 {
            if d <= 0.0 { 1.0 } else { 0.0 }
        } else {
            let t = safe_clamp_f32(0.5 - d / self.feather, 0.0, 1.0);
            t * t * (3.0 - 2.0 * t)
        };
        let keep = if self.invert { 1.0 - inside } else { inside };
        safe_clamp_f32(1.0 - self.opacity * (1.0 - keep), 0.0, 1.0)
    }

    /// Applies the geometric alpha mask to one straight-alpha linear pixel.
    #[inline]
    #[must_use]
    pub fn apply(&self, px: Rgba32F, u: f32, v: f32, aspect: f32) -> Rgba32F {
        let p = px.sanitized();
        let a = p.a * self.coverage(u, v, aspect);
        if a <= 1e-6 {
            Rgba32F::TRANSPARENT
        } else {
            Rgba32F::new(p.r, p.g, p.b, safe_clamp_f32(a, 0.0, 1.0))
        }
    }
}

/// Resolution-independent geometric alpha matte (ellipse, rounded rectangle, or regular polygon).
#[derive(Debug, Default)]
pub struct ShapeMatteEffect;

impl EffectPlugin for ShapeMatteEffect {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: SHAPE_MATTE_ID.to_owned(),
            label: "Bulldog Shape Matte".to_owned(),
            grouping: "Bulldog Caeruleus Nebulosus".to_owned(),
            description: "Resolution-independent geometric alpha matte (ellipse, rounded rectangle, or regular polygon) with smooth feather and inversion.".to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params: vec![
                ParamDescriptor::choice(
                    "shape",
                    "Shape",
                    "Geometric silhouette used for the alpha mask",
                    0,
                    &SHAPE_KINDS,
                ),
                ParamDescriptor::point2d(
                    "center",
                    "Center",
                    "Normalized shape center position",
                    [0.5, 0.5],
                    [0.0, 0.0],
                    [1.0, 1.0],
                ),
                ParamDescriptor::double(
                    "width",
                    "Width",
                    "Shape width in isotropic frame-height units",
                    0.6,
                    0.0,
                    2.0,
                ),
                ParamDescriptor::double(
                    "height",
                    "Height",
                    "Shape height in isotropic frame-height units",
                    0.6,
                    0.0,
                    2.0,
                ),
                ParamDescriptor::double(
                    "corner_radius",
                    "Corner Radius",
                    "Relative corner rounding for Rounded Rect (0 = sharp, 1 = pill)",
                    0.15,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::int(
                    "sides",
                    "Polygon Sides",
                    "Number of edges for Polygon shape",
                    6,
                    3,
                    12,
                ),
                ParamDescriptor::double(
                    "rotation",
                    "Rotation",
                    "Shape rotation in degrees",
                    0.0,
                    -180.0,
                    180.0,
                ),
                ParamDescriptor::double(
                    "feather",
                    "Feather",
                    "Normalized soft edge width around the silhouette",
                    0.02,
                    0.0,
                    0.5,
                ),
                ParamDescriptor::boolean(
                    "invert",
                    "Invert",
                    "Punch a hole inside the shape instead of keeping the interior",
                    false,
                ),
                ParamDescriptor::double(
                    "opacity",
                    "Matte Strength",
                    "Strength of alpha masking (0 = pass-through, 1 = full cutout)",
                    1.0,
                    0.0,
                    1.0,
                ),
            ],
        }
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        (params.get_double("opacity", 1.0, 0.0, 1.0) <= 1e-6).then_some(IdentityClip::Source)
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
        let mask = ShapeMask::from_params(params);
        let width = src.width();
        let height = src.height();
        output.resize_clear(width, height)?;
        if mask.opacity <= 1e-6 {
            return output.copy_from(src);
        }

        let inv_w = safe_div_f32(1.0, width as f32, 1.0);
        let inv_h = safe_div_f32(1.0, height as f32, 1.0);
        let aspect = safe_div_f32(width as f32, height as f32, 1.0);
        let src_pixels = src.pixels();
        let w_usize = width as usize;

        render_rows_parallel(output, ctx.abort, |y, out_row| {
            let v = (y as f32 + 0.5) * inv_h;
            let start = (y as usize).saturating_mul(w_usize);
            if let Some(s_row) = src_pixels.get(start..start + w_usize) {
                for (x, (s, o)) in s_row.iter().zip(out_row.iter_mut()).enumerate() {
                    let u = (x as f32 + 0.5) * inv_w;
                    *o = mask.apply(*s, u, v, aspect);
                }
            }
        })
    }
}

/// Returns static descriptors for every plugin in the Caeruleus Nebulosus suite.
#[must_use]
pub fn suite_descriptors() -> Vec<EffectDescriptor> {
    suite_plugins()
        .into_iter()
        .map(|p| p.descriptor())
        .collect()
}

/// Instantiates every plugin in the Caeruleus Nebulosus suite.
#[must_use]
pub fn suite_plugins() -> Vec<Box<dyn EffectPlugin>> {
    vec![Box::new(LetterboxMatteEffect), Box::new(ShapeMatteEffect)]
}

bulldog_ofx::register_ofx_suite!(
    (
        CAERULEUS_LETTERBOX_MATTE,
        c"br.com.bulldog.complements.caeruleus_nebulosus.letterbox_matte",
        1,
        0,
        || Box::new(LetterboxMatteEffect)
    ),
    (
        CAERULEUS_SHAPE_MATTE,
        c"br.com.bulldog.complements.caeruleus_nebulosus.shape_matte",
        1,
        0,
        || Box::new(ShapeMatteEffect)
    ),
);

#[cfg(test)]
mod tests {
    use bulldog_core::{BackendKind, NeverAbort, ParamValue, RectD, RectI};
    use bulldog_ofx::validate_suite;

    use super::*;

    #[test]
    fn letterbox_masks_edges_and_preserves_center() {
        assert!(validate_suite(&suite_descriptors()).is_ok());

        let effect = LetterboxMatteEffect;
        let mut pool = BufferPool::new();
        let mut src = pool.acquire(20, 20).unwrap();
        for px in src.pixels_mut() {
            *px = Rgba32F::WHITE;
        }
        let mut out = pool.acquire(20, 20).unwrap();
        let params = ParamSet::defaults_from(&effect.descriptor().params);
        let ctx = RenderContext {
            frame_time: 0.0,
            render_scale: [1.0, 1.0],
            bounds: RectI::new(0, 0, 20, 20),
            rod: RectD::new(0.0, 0.0, 20.0, 20.0),
            color_space: bulldog_core::ColorSpace::Linear,
            premult: bulldog_core::PreMultiplication::Opaque,
            backend: BackendKind::Cpu,
            abort: &NeverAbort,
        };
        let inputs = RenderInputs {
            source: Some(&src),
            source_from: None,
            source_to: None,
        };
        effect
            .render(&inputs, &mut out, &params, &ctx, &mut pool)
            .unwrap();

        assert!(out.get_pixel(10, 0).unwrap().r < 0.05);
        assert!(out.get_pixel(10, 10).unwrap().r > 0.99);
        assert!(out.get_pixel(10, 19).unwrap().r < 0.05);
    }

    #[test]
    fn shape_matte_cuts_ellipse_rounded_rect_and_polygon_with_invert() {
        assert!(validate_suite(&suite_descriptors()).is_ok());

        for shape in 0..SHAPE_KINDS.len() {
            let mut params = ParamSet::defaults_from(&ShapeMatteEffect.descriptor().params);
            params.insert("shape", ParamValue::Choice(shape));
            params.insert("feather", ParamValue::Double(0.0));
            let mask = ShapeMask::from_params(&params);

            // Center is inside (alpha = 1), far corner is outside (alpha = 0).
            assert!((mask.coverage(0.5, 0.5, 1.0) - 1.0).abs() < 1e-6);
            assert!(mask.coverage(0.02, 0.02, 1.0) < 1e-6);

            params.insert("invert", ParamValue::Bool(true));
            let inv = ShapeMask::from_params(&params);
            assert!(inv.coverage(0.5, 0.5, 1.0) < 1e-6);
            assert!((inv.coverage(0.02, 0.02, 1.0) - 1.0).abs() < 1e-6);
        }
    }

    #[test]
    fn shape_matte_identity_and_hostile_inputs() {
        let mut params = ParamSet::defaults_from(&ShapeMatteEffect.descriptor().params);
        assert_eq!(ShapeMatteEffect.is_identity(&params, 0.0), None);
        params.insert("opacity", ParamValue::Double(0.0));
        assert_eq!(
            ShapeMatteEffect.is_identity(&params, 0.0),
            Some(IdentityClip::Source)
        );

        let mut zero_size = ParamSet::defaults_from(&ShapeMatteEffect.descriptor().params);
        zero_size.insert("width", ParamValue::Double(0.0));
        let mask = ShapeMask::from_params(&zero_size);
        let out = mask.apply(
            Rgba32F::new(f32::NAN, f32::INFINITY, 0.5, 1.0),
            f32::NAN,
            f32::INFINITY,
            0.0,
        );
        for c in [out.r, out.g, out.b, out.a] {
            assert!(c.is_finite(), "{out:?}");
        }
    }
}
