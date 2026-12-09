//! **Bulldog Spotlight Beam** — 2.5D cone spotlight with soft penumbra and specular relief.
//!
//! Illuminates the footage with a directional 2.5D spotlight cone defined by movable `source`
//! and `target` points, configurable beam angle, soft penumbra, distance falloff, ambient dim,
//! and optional luminance-gradient specular surface relief.

use bulldog_core::{
    BufferPool, CoreError, CoreResult, EffectContext, EffectDescriptor, EffectPlugin, HandleShape,
    IdentityClip, LinearFrame, OverlayHandle, OverlaySpec, ParamDescriptor, ParamSet,
    RenderContext, RenderInputs, Rgba32F, render_rows_parallel, safe_clamp_f32, safe_div_f32,
};

/// OpenFX identifier for the Sapphirus Spotlight Beam 2.5D lighting effect.
pub const SPOTLIGHT_BEAM_ID: &str = "br.com.bulldog.complements.sapphirus.spotlight_beam";

/// 2.5D directional cone spotlight with soft penumbra, distance falloff, and optional bump relief.
#[derive(Debug, Default)]
pub struct SpotlightBeamEffect;

impl EffectPlugin for SpotlightBeamEffect {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: SPOTLIGHT_BEAM_ID.to_owned(),
            label: "Bulldog Spotlight Beam".to_owned(),
            grouping: "Bulldog Sapphirus".to_owned(),
            description: "2.5D directional spotlight cone with movable emitter and target, soft penumbra, distance attenuation, ambient dim, and optional Sobel specular relief."
                .to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Filter,
            params: vec![
                ParamDescriptor::point2d(
                    "source_pos",
                    "Light Source",
                    "Normalized 2D position of the spotlight emitter",
                    [0.2, 0.95],
                    [-0.5, -0.5],
                    [1.5, 1.5],
                ),
                ParamDescriptor::point2d(
                    "target_pos",
                    "Light Target",
                    "Normalized 2D focal point illuminated on the image plane",
                    [0.55, 0.45],
                    [0.0, 0.0],
                    [1.0, 1.0],
                ),
                ParamDescriptor::double(
                    "cone_angle",
                    "Cone Angle",
                    "Half-angle of the spotlight beam cone in degrees",
                    28.0,
                    4.0,
                    80.0,
                ),
                ParamDescriptor::double(
                    "penumbra",
                    "Edge Penumbra",
                    "Relative softness of the cone outer falloff",
                    0.45,
                    0.02,
                    1.0,
                ),
                ParamDescriptor::double(
                    "intensity",
                    "Beam Intensity",
                    "Peak spotlight illumination gain in linear light",
                    1.8,
                    0.0,
                    6.0,
                ),
                ParamDescriptor::double(
                    "ambient",
                    "Ambient Level",
                    "Baseline illumination outside the spotlight cone (1.0 = un-dimmed)",
                    0.22,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::double(
                    "relief_specular",
                    "Surface Relief",
                    "Optional luminance-gradient specular glint catching the spotlight",
                    0.25,
                    0.0,
                    2.0,
                ),
                ParamDescriptor::rgba(
                    "light_color",
                    "Light Color",
                    "Linear color tint of the spotlight beam",
                    [1.0, 0.94, 0.82, 1.0],
                ),
                ParamDescriptor::double(
                    "mix",
                    "Mix",
                    "Blend between original frame (0.0) and lit scene (1.0)",
                    1.0,
                    0.0,
                    1.0,
                ),
            ],
        }
    }

    fn overlay_spec(&self, _params: &ParamSet) -> Option<OverlaySpec> {
        Some(OverlaySpec::segment(
            OverlayHandle::new("source_pos", "Light Source")
                .with_color([1.0, 0.84, 0.25, 1.0])
                .with_shape(HandleShape::Diamond),
            OverlayHandle::new("target_pos", "Light Target")
                .with_color([0.20, 0.92, 1.0, 1.0])
                .with_shape(HandleShape::Crosshair),
            [1.0, 0.88, 0.40, 0.85],
            true,
        ))
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        let mix = params.get_double("mix", 1.0, 0.0, 1.0);
        if mix <= 1e-6 {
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
        let [su, sv] = params.get_point2d("source_pos", [0.2, 0.95], [-0.5, -0.5], [1.5, 1.5]);
        let [tu, tv] = params.get_point2d("target_pos", [0.55, 0.45], [0.0, 0.0], [1.0, 1.0]);
        let cone_rad = (params.get_double("cone_angle", 28.0, 4.0, 80.0) as f32).to_radians();
        let penumbra = params.get_double("penumbra", 0.45, 0.02, 1.0) as f32;
        let intensity = params.get_double("intensity", 1.8, 0.0, 6.0) as f32;
        let ambient = params.get_double("ambient", 0.22, 0.0, 1.0) as f32;
        let relief_spec = params.get_double("relief_specular", 0.25, 0.0, 2.0) as f32;
        let [lr, lg, lb, _] = params.get_rgba("light_color", [1.0, 0.94, 0.82, 1.0]);
        let mix = params.get_double("mix", 1.0, 0.0, 1.0) as f32;

        let width = src.width();
        let height = src.height();
        output.resize_clear(width, height)?;

        let src_pixels = src.pixels();
        let w_usize = width as usize;

        if mix <= 1e-6 {
            return render_rows_parallel(output, ctx.abort, |y, out_row| {
                let start = (y as usize).saturating_mul(w_usize);
                if let Some(s_row) = src_pixels.get(start..start + w_usize) {
                    for (s, o) in s_row.iter().zip(out_row.iter_mut()) {
                        *o = s.sanitized();
                    }
                }
            });
        }

        let inv_w = safe_div_f32(1.0, width as f32, 1.0);
        let inv_h = safe_div_f32(1.0, height as f32, 1.0);
        let aspect = safe_div_f32(width as f32, height as f32, 1.0);

        // 3D emitter positioned above the image plane at `z = 0.65`, aiming at target `(tx, ty, 0)`.
        let lx = su * aspect;
        let ly = sv;
        let lz = 0.65_f32;
        let tx = tu * aspect;
        let ty = tv;

        let aim_x = tx - lx;
        let aim_y = ty - ly;
        let aim_z = -lz;
        let aim_len = (aim_x * aim_x + aim_y * aim_y + aim_z * aim_z)
            .sqrt()
            .max(1e-5);
        let (ax, ay, az) = (aim_x / aim_len, aim_y / aim_len, aim_z / aim_len);

        let cos_outer = cone_rad.cos();
        let cos_inner = (cone_rad * (1.0 - penumbra * 0.85)).cos();
        let cos_span = (cos_inner - cos_outer).max(1e-4);

        render_rows_parallel(output, ctx.abort, |y, out_row| {
            let py = (y as f32 + 0.5) * inv_h;
            let yi = y as i32;
            let start = (y as usize).saturating_mul(w_usize);
            let Some(s_row) = src_pixels.get(start..start + w_usize) else {
                return;
            };

            for (x, (s, o)) in s_row.iter().zip(out_row.iter_mut()).enumerate() {
                let clean = s.sanitized();
                if clean.a <= 1e-6 {
                    *o = Rgba32F::TRANSPARENT;
                    continue;
                }
                let px = (x as f32 + 0.5) * inv_w * aspect;

                // Vector from light emitter to surface point `(px, py, 0)`.
                let dx = px - lx;
                let dy = py - ly;
                let dz = -lz;
                let dist2 = dx * dx + dy * dy + dz * dz;
                let dist = dist2.sqrt().max(1e-5);
                let (vx, vy, vz) = (dx / dist, dy / dist, dz / dist);

                let spot_cos = vx * ax + vy * ay + vz * az;
                let cone_t = safe_clamp_f32((spot_cos - cos_outer) / cos_span, 0.0, 1.0);
                let cone_mask = cone_t * cone_t * (3.0 - 2.0 * cone_t);

                let atten = safe_div_f32(1.0, 0.45 + 0.75 * dist2, 0.0);
                let beam = cone_mask * atten * intensity;

                // Optional Blinn-Phong specular glint from image luminance relief gradient.
                let mut spec = 0.0_f32;
                if relief_spec > 1e-5 && beam > 1e-4 {
                    let xi = x as i32;
                    let gx = src.get_pixel_clamped(xi + 1, yi).luma_rec709()
                        - src.get_pixel_clamped(xi - 1, yi).luma_rec709();
                    let gy = src.get_pixel_clamped(xi, yi + 1).luma_rec709()
                        - src.get_pixel_clamped(xi, yi - 1).luma_rec709();
                    let nx = -gx * 3.5;
                    let ny = -gy * 3.5;
                    let n_len = (nx * nx + ny * ny + 1.0).sqrt();
                    let (nx, ny, nz) = (nx / n_len, ny / n_len, 1.0 / n_len);
                    // Half-vector between incoming light `-v` and view `(0, 0, 1)`.
                    let hx = -vx;
                    let hy = -vy;
                    let hz = -vz + 1.0;
                    let h_len = (hx * hx + hy * hy + hz * hz).sqrt().max(1e-5);
                    let ndoth = ((nx * hx + ny * hy + nz * hz) / h_len).max(0.0);
                    spec = ndoth.powf(24.0) * beam * relief_spec * 0.45;
                }

                let rr = clean.r.max(0.0) * (ambient + beam * lr.max(0.0)) + spec * lr.max(0.0);
                let rg = clean.g.max(0.0) * (ambient + beam * lg.max(0.0)) + spec * lg.max(0.0);
                let rb = clean.b.max(0.0) * (ambient + beam * lb.max(0.0)) + spec * lb.max(0.0);

                let lit = Rgba32F::new(rr, rg, rb, clean.a);
                *o = if mix >= 1.0 - 1e-6 {
                    lit
                } else {
                    clean.lerp(lit, mix)
                };
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use bulldog_core::{
        BackendKind, ColorSpace, NeverAbort, ParamValue, PreMultiplication, RectD, RectI,
    };

    use super::*;

    #[test]
    fn spotlight_beam_illuminates_target_brighter_than_corner_and_respects_identity() {
        let effect = SpotlightBeamEffect;
        let mut p = ParamSet::defaults_from(&effect.descriptor().params);
        assert_eq!(effect.is_identity(&p, 0.0), None);
        p.insert("mix", ParamValue::Double(0.0));
        assert_eq!(effect.is_identity(&p, 0.0), Some(IdentityClip::Source));

        let mut pool = BufferPool::new();
        let mut src = pool.acquire(32, 32).unwrap();
        src.pixels_mut().fill(Rgba32F::new(0.4, 0.4, 0.4, 1.0));

        let ctx = RenderContext {
            frame_time: 0.0,
            render_scale: [1.0, 1.0],
            bounds: RectI::new(0, 0, 32, 32),
            rod: RectD::new(0.0, 0.0, 32.0, 32.0),
            color_space: ColorSpace::Linear,
            premult: PreMultiplication::Opaque,
            backend: BackendKind::Cpu,
            abort: &NeverAbort,
        };
        let inputs = RenderInputs::single(&src);
        let mut out = pool.acquire(1, 1).unwrap();

        let active = ParamSet::defaults_from(&effect.descriptor().params);
        effect
            .render(&inputs, &mut out, &active, &ctx, &mut pool)
            .unwrap();

        let target_px = out.get_pixel(18, 14).unwrap();
        let corner_px = out.get_pixel(1, 1).unwrap();
        assert!(
            target_px.r > corner_px.r * 2.5,
            "target={target_px:?} corner={corner_px:?}"
        );
    }
}
