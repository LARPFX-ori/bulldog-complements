//! **Bulldog Crystal Zoom** — Refractive prism-faceted radial zoom transition with chromatic dispersion.
//!
//! Fractures the radial zoom transition through angular crystalline prism facets that displace
//! R, G, and B wavelengths separately and catch bright facet specular glints at the cut midpoint.

use core::f32::consts::{PI, TAU};

use bulldog_core::{
    BufferPool, CoreError, CoreResult, EffectContext, EffectDescriptor, EffectPlugin, IdentityClip,
    LinearFrame, ParamDescriptor, ParamSet, RenderContext, RenderInputs, Rgba32F,
    render_rows_parallel, safe_clamp_f32, safe_div_f32,
};

/// OpenFX identifier for the Glass Brokers Crystal Zoom transition.
pub const CRYSTAL_ZOOM_ID: &str = "br.com.bulldog.complements.glass_brokers.crystal_zoom";

/// Faceted prism radial zoom transition with RGB chromatic dispersion and specular edge glint.
#[derive(Debug, Default)]
pub struct CrystalZoomTransition;

#[inline]
fn mirror_unit(v: f32) -> f32 {
    let m = v.rem_euclid(2.0);
    if m <= 1.0 { m } else { 2.0 - m }
}

impl EffectPlugin for CrystalZoomTransition {
    fn descriptor(&self) -> EffectDescriptor {
        EffectDescriptor {
            identifier: CRYSTAL_ZOOM_ID.to_owned(),
            label: "Bulldog Crystal Zoom".to_owned(),
            grouping: "Bulldog Glass Brokers".to_owned(),
            description: "Radial zoom transition refracted through angular crystal prism facets with RGB chromatic dispersion and specular glints."
                .to_owned(),
            version_major: 1,
            version_minor: 0,
            context: EffectContext::Transition,
            params: vec![
                ParamDescriptor::double(
                    "Transition",
                    "Transition",
                    "Normalized transition progress (0.0 = SourceFrom, 1.0 = SourceTo)",
                    0.0,
                    0.0,
                    1.0,
                ),
                ParamDescriptor::int(
                    "facets",
                    "Crystal Facets",
                    "Number of radial prism facets around the focal axis",
                    8,
                    3,
                    24,
                ),
                ParamDescriptor::double(
                    "zoom_depth",
                    "Zoom Strength",
                    "Peak optical zoom acceleration across the transition",
                    0.65,
                    0.05,
                    1.8,
                ),
                ParamDescriptor::double(
                    "refraction",
                    "Facet Refraction",
                    "Peak prism facet refraction offset at midpoint",
                    0.12,
                    0.0,
                    0.35,
                ),
                ParamDescriptor::double(
                    "dispersion",
                    "Chromatic Dispersion",
                    "Peak RGB spectral separation across crystal facets",
                    0.045,
                    0.0,
                    0.15,
                ),
                ParamDescriptor::double(
                    "glint",
                    "Facet Edge Glint",
                    "Specular crystalline glint along facet seams at midpoint",
                    0.35,
                    0.0,
                    1.5,
                ),
            ],
        }
    }

    fn is_identity(&self, params: &ParamSet, _frame_time: f64) -> Option<IdentityClip> {
        let p = params.get_double("Transition", 0.0, 0.0, 1.0);
        if p <= 1e-6 {
            Some(IdentityClip::SourceFrom)
        } else if p >= 1.0 - 1e-6 {
            Some(IdentityClip::SourceTo)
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
        let Some(from_img) = inputs.source_from else {
            return Err(CoreError::MissingInputClip("SourceFrom"));
        };
        let Some(to_img) = inputs.source_to else {
            return Err(CoreError::MissingInputClip("SourceTo"));
        };
        let progress = params.get_double("Transition", 0.0, 0.0, 1.0) as f32;
        let width = from_img.width().max(to_img.width());
        let height = from_img.height().max(to_img.height());
        output.resize_clear(width, height)?;

        let inv_w = safe_div_f32(1.0, width as f32, 1.0);
        let inv_h = safe_div_f32(1.0, height as f32, 1.0);
        if progress <= 1e-6 {
            return render_rows_parallel(output, ctx.abort, |y, row| {
                let v = (y as f32 + 0.5) * inv_h;
                for (x, o) in row.iter_mut().enumerate() {
                    let u = (x as f32 + 0.5) * inv_w;
                    *o = from_img.sample_bilinear(u, v, true).sanitized();
                }
            });
        }
        if progress >= 1.0 - 1e-6 {
            return render_rows_parallel(output, ctx.abort, |y, row| {
                let v = (y as f32 + 0.5) * inv_h;
                for (x, o) in row.iter_mut().enumerate() {
                    let u = (x as f32 + 0.5) * inv_w;
                    *o = to_img.sample_bilinear(u, v, true).sanitized();
                }
            });
        }

        let facets = params.get_int("facets", 8, 3, 24) as f32;
        let zoom_depth = params.get_double("zoom_depth", 0.65, 0.05, 1.8) as f32;
        let refraction = params.get_double("refraction", 0.12, 0.0, 0.35) as f32;
        let dispersion = params.get_double("dispersion", 0.045, 0.0, 0.15) as f32;
        let glint = params.get_double("glint", 0.35, 0.0, 1.5) as f32;

        let aspect = safe_div_f32(width as f32, height as f32, 1.0);
        let inv_aspect = safe_div_f32(1.0, aspect, 1.0);
        let peak = (progress * PI).sin().max(0.0);
        let ease = 0.5 - 0.5 * (progress * PI).cos();

        let from_scale = 2.0_f32.powf(-ease * zoom_depth * 1.25);
        let to_scale = 2.0_f32.powf((1.0 - ease) * zoom_depth * 1.25);
        let twist = peak * 0.45;
        let sector = TAU / facets;

        let blend_t = safe_clamp_f32((progress - 0.30) / 0.40, 0.0, 1.0);
        let smooth_blend = blend_t * blend_t * (3.0 - 2.0 * blend_t);

        let sample_prism = |img: &LinearFrame,
                            dx: f32,
                            dy: f32,
                            scale: f32,
                            nx: f32,
                            ny: f32,
                            refr: f32,
                            disp: f32|
         -> Rgba32F {
            let su_g = mirror_unit(0.5 + (dx * scale + nx * refr) * inv_aspect);
            let sv_g = mirror_unit(0.5 + (dy * scale + ny * refr));
            if disp <= 1e-5 {
                return img.sample_bilinear(su_g, sv_g, true).sanitized();
            }
            let su_r = mirror_unit(0.5 + (dx * scale + nx * (refr + disp)) * inv_aspect);
            let sv_r = mirror_unit(0.5 + (dy * scale + ny * (refr + disp)));
            let su_b = mirror_unit(0.5 + (dx * scale + nx * (refr - disp)) * inv_aspect);
            let sv_b = mirror_unit(0.5 + (dy * scale + ny * (refr - disp)));
            let pr = img.sample_bilinear(su_r, sv_r, true).sanitized();
            let pg = img.sample_bilinear(su_g, sv_g, true).sanitized();
            let pb = img.sample_bilinear(su_b, sv_b, true).sanitized();
            Rgba32F::new(pr.r, pg.g, pb.b, pg.a)
        };

        render_rows_parallel(output, ctx.abort, |y, out_row| {
            let v = (y as f32 + 0.5) * inv_h;
            let dy = v - 0.5;
            for (x, o) in out_row.iter_mut().enumerate() {
                let u = (x as f32 + 0.5) * inv_w;
                let dx = (u - 0.5) * aspect;

                let r = dx.hypot(dy);
                let ang = (dy.atan2(dx) + twist).rem_euclid(TAU);
                let facet_idx = (ang / sector).floor();
                let local_ang = (ang - facet_idx * sector) / sector; // 0..1 inside facet wedge
                let ring_idx = (r * 3.5).floor();

                // Facet normal vector rotates discretely per crystal wedge & radial ring.
                let facet_angle = (facet_idx + 0.5) * sector + ring_idx * 0.65;
                let (ny, nx) = facet_angle.sin_cos();
                let radial_weight = safe_clamp_f32(r * 1.6, 0.15, 1.0);
                let cur_refr = refraction * peak * radial_weight;
                let cur_disp = dispersion * peak * radial_weight;

                let px = if smooth_blend <= 1e-5 {
                    sample_prism(from_img, dx, dy, from_scale, nx, ny, cur_refr, cur_disp)
                } else if smooth_blend >= 1.0 - 1e-5 {
                    sample_prism(to_img, dx, dy, to_scale, nx, ny, cur_refr, cur_disp)
                } else {
                    let a = sample_prism(from_img, dx, dy, from_scale, nx, ny, cur_refr, cur_disp)
                        .premultiply();
                    let b = sample_prism(to_img, dx, dy, to_scale, nx, ny, cur_refr, cur_disp)
                        .premultiply();
                    a.lerp(b, smooth_blend).unpremultiply()
                };

                // Specular glint right along facet boundaries.
                let edge_dist = local_ang.min(1.0 - local_ang);
                let seam_glint = if edge_dist < 0.08 && glint > 1e-5 {
                    let g = 1.0 - edge_dist / 0.08;
                    g * g * glint * peak * radial_weight * 0.65
                } else {
                    0.0
                };

                *o = Rgba32F::new(
                    px.r.max(0.0) + seam_glint * 0.92,
                    px.g.max(0.0) + seam_glint * 0.96,
                    px.b.max(0.0) + seam_glint * 1.08,
                    px.a,
                );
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
    fn crystal_zoom_disperses_facets_at_midpoint_and_respects_endpoints() {
        let effect = CrystalZoomTransition;
        let mut p = ParamSet::defaults_from(&effect.descriptor().params);
        assert_eq!(effect.is_identity(&p, 0.0), Some(IdentityClip::SourceFrom));
        p.insert("Transition", ParamValue::Double(1.0));
        assert_eq!(effect.is_identity(&p, 0.0), Some(IdentityClip::SourceTo));

        let mut pool = BufferPool::new();
        let mut from = pool.acquire(32, 32).unwrap();
        let mut to = pool.acquire(32, 32).unwrap();
        for y in 0..32u32 {
            for x in 0..32u32 {
                let v = x as f32 / 31.0;
                from.set_pixel(x, y, Rgba32F::new(v, v, v, 1.0));
                to.set_pixel(x, y, Rgba32F::new(1.0 - v, 1.0 - v, 1.0 - v, 1.0));
            }
        }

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
        let inputs = RenderInputs {
            source_from: Some(&from),
            source_to: Some(&to),
            ..Default::default()
        };
        let mut out = pool.acquire(1, 1).unwrap();
        p.insert("Transition", ParamValue::Double(0.5));
        effect
            .render(&inputs, &mut out, &p, &ctx, &mut pool)
            .unwrap();

        // Chromatic dispersion separates neutral gradients into R != B.
        assert!(out.pixels().iter().any(|px| (px.r - px.b).abs() > 0.02));
    }
}
